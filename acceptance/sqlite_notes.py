"""Three real Notes replicas, one real server and a loopback fault injector.

cargo build --locked -p sqlite-sync --bins
python3 acceptance/sqlite_notes.py
"""

import concurrent.futures
import contextlib
import http.client
import http.server
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile
import threading
import time
import urllib.parse

ROOT = Path(__file__).resolve().parents[1]


def require(test, message):
    if not test:
        raise AssertionError(message)


class Forward(http.server.BaseHTTPRequestHandler):
    """Only delay or drop transport. The Rust server performs every commit."""

    def log_message(self, *args):
        pass

    def forward(self):
        proxy = self.server
        push = urllib.parse.urlsplit(self.path).path.endswith('/push')
        body = self.rfile.read(int(self.headers.get('Content-Length', '0')))
        if push:
            proxy.pushes.append(body)
            if proxy.gate:
                proxy.gate.wait(timeout=10)
        upstream = http.client.HTTPConnection(proxy.address, timeout=10)
        try:
            headers = {k: v for k, v in self.headers.items()
                       if k.lower() in ('content-type', 'authorization')}
            upstream.request(self.command, self.path, body, headers)
            response = upstream.getresponse()
            payload = response.read()
        finally:
            upstream.close()
        if push and proxy.drop and response.status == 200:
            # We read the entire response after commit, then close without sending any byte.
            proxy.lost = payload
            self.close_connection = True
            return
        if self.path.split('?')[0].endswith('/changes') and response.status == 200:
            proxy.pages.append(json.loads(payload))
            if len(proxy.pages) == proxy.drop_page:
                self.close_connection = True
                return
        self.send_response(response.status)
        self.send_header('Content-Type', response.getheader('Content-Type', 'application/json'))
        self.send_header('Content-Length', str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    do_GET = do_POST = forward


@contextlib.contextmanager
def proxy_server():
    with http.server.ThreadingHTTPServer(('127.0.0.1', 0), Forward) as proxy:
        proxy.pushes, proxy.lost, proxy.gate, proxy.drop = [], None, None, False
        proxy.pages, proxy.drop_page = [], None
        proxy.url = f'http://127.0.0.1:{proxy.server_port}'
        thread = threading.Thread(target=proxy.serve_forever, daemon=True)
        thread.start()
        try:
            yield proxy
        finally:
            proxy.shutdown()
            thread.join()


def binary(name):
    target = Path(os.environ.get('CARGO_TARGET_DIR', ROOT / 'target')).resolve()
    return target / 'debug' / (name + ('.exe' if os.name == 'nt' else ''))


@contextlib.contextmanager
def server(home, proxy):
    """Hard stop the server on exit, keeping its file and the client URL intact."""
    log = home / 'server.log'
    with log.open('wb') as out:
        process = subprocess.Popen([binary('syncd'), home / 'server.db', '127.0.0.1:0'],
                                   cwd=home, stdout=out, stderr=subprocess.STDOUT)
        try:
            deadline = time.monotonic() + 15
            while process.poll() is None and time.monotonic() < deadline:
                for line in log.read_text(encoding='utf-8').splitlines():
                    if line.startswith('http://127.0.0.1:'):
                        proxy.address = urllib.parse.urlsplit(line).netloc
                        yield
                        return
                time.sleep(0.025)
            raise RuntimeError('syncd failed to start: ' + log.read_text(encoding='utf-8'))
        finally:
            process.kill()
            process.wait(timeout=5)


def disk_rows(path):
    with contextlib.closing(sqlite3.connect(path.as_uri() + '?mode=ro', uri=True)) as db:
        db.row_factory = sqlite3.Row
        return [dict(row) for row in db.execute('SELECT id,title,body,color FROM notes ORDER BY id')]


def exercise(home, proxy):
    def cli(device, *args, fail=False, **env):
        command = [binary('notes'), home / f'{device}.db', *args]
        environ = {**os.environ, **env}
        if args[0] != 'sync':
            environ.pop('SYNC_TOKEN')
        p = subprocess.run(command, cwd=home, env=environ, capture_output=True,
                           encoding='utf-8', timeout=30)
        require(p.returncode == (1 if fail else 0), f'{device} {args}: {p.returncode} {p.stderr} {p.stdout}')
        if not fail:
            return json.loads(p.stdout)

    def sync(device, **kwargs):
        return cli(device, 'sync', proxy.url, **kwargs)

    def state(device, seq, pending=0, conflicts=0):
        status = cli(device, 'status')
        actual = (status['cursor'], status['pending'], status['conflicts'])
        expected = (seq, pending, conflicts)
        require(actual == expected, f'{device}: expected {expected}, got {status}')

    def converge(seq, rows):
        for device in 'ABC':
            sync(device)
            state(device, seq)
            require(cli(device, 'list') == rows, f'{device}: CLI diverged at {seq}')
        for name in ['A', 'B', 'C', 'server']:
            actual = disk_rows(home / f'{name}.db')
            require(actual == rows, f'{name}: persisted contents diverged at {seq}: {actual}')

    row = dict(id='memo', title='草案', body='review\n✅', color='gray')
    cli('A', 'add', *row.values())
    state('A', 0, pending=1)
    require(cli('A', 'list') == [row], 'offline write missing on restart')
    with server(home, proxy):
        sync('A', SYNC_TOKEN='wrong-token-untrusted', fail=True)
        state('A', 0, pending=1)
        require(not disk_rows(home / 'server.db'), 'unauthorized write reached server')
        converge(1, [row])
        cli('B', 'set', 'memo', 'title', row['title'])
        state('B', 1)
        print('ok  offline creation, invalid token, no-op, three persistent replicas')

        # No POST can reach the server until all three are in flight at the same base.
        for device, field, value in [('A', 'title', '定稿'), ('B', 'body', 'ready'), ('C', 'color', 'blue')]:
            cli(device, 'set', 'memo', field, value)
            row[field] = value
        proxy.gate = threading.Barrier(3)
        with concurrent.futures.ThreadPoolExecutor(3) as pool:
            list(pool.map(sync, 'ABC'))
        proxy.gate = None
        pushes = [json.loads(body) for body in proxy.pushes[-3:]]
        require(len({p['replica'] for p in pushes}) == 3 and all(p['base'] == 1 for p in pushes),
                'race did not exercise three independent stale snapshots')
        converge(4, [row])
        print('ok  three simultaneous edits merged into one note')

        row['title'] = 'exactly once'
        op = cli('A', 'set', 'memo', 'title', row['title'])['op']
        proxy.drop = True
        sync('A', fail=True)
        proxy.drop = False
        require(proxy.lost and json.loads(proxy.lost)['seq'] == 5, 'proxy missed committed response')
        frozen = proxy.pushes[-1]
        require(json.loads(frozen)['op'] == op, 'wrong operation acknowledged')
        state('A', 4, pending=1)
        require(disk_rows(home / 'server.db') == [row], 'commit missing before server crash')

    with server(home, proxy):
        row['color'] = 'green'
        cli('B', 'set', 'memo', 'color', row['color'])
        sync('B')
        sync('A')
        require(proxy.pushes[-1] == frozen, 'retry mutated frozen request')
        own = [p for p in proxy.pushes if json.loads(p)['op'] == op]
        require(len(own) >= 2 and all(p == frozen for p in own), 'retry did not preserve the same bytes')
        converge(6, [row])
        print('ok  dropped ACK, hard restart, intervening write, byte-identical retry')

        drafts = ['草稿1', '草稿2']
        ops = [cli('B', 'set', 'memo', 'body', text)['op'] for text in drafts]
        row['body'] = 'published'
        cli('A', 'set', 'memo', 'body', row['body'])
        sync('A')
        sync('B')
        state('B', 7, conflicts=2)
        require(cli('B', 'list') == [row], 'rejected draft visible as published')
        conflicts = cli('B', 'conflicts')
        require([c['op'] for c in conflicts] == ops, 'lost draft or dependent operation')
        require([c['changes'][0]['after']['body'] for c in conflicts] == drafts, 'draft text lost')
        for op in ops:
            cli('B', 'dismiss', op)
        row['body'] += ' + ' + drafts[-1]
        cli('B', 'set', 'memo', 'body', row['body'])
        sync('B')
        converge(8, [row])
        print('ok  conflicting edit, dependent drafts, explicit resolution')

        stale = cli('C', 'set', 'memo', 'title', 'late')['op']
        cli('A', 'delete', 'memo')
        sync('A')
        sync('C')
        state('C', 9, conflicts=1)
        require(cli('C', 'conflicts')[0]['op'] == stale, 'deleted note lost its pending draft')
        cli('C', 'dismiss', stale)
        converge(9, [])
        print('ok  deletion rejected stale update without resurrection')

        rows = [dict(id=f'n{i:02}', title=f'题目 {i}', body='multi-page', color='gray') for i in range(35)]
        for note in rows:
            cli('B', 'add', *note.values())
        sync('B')
        state('B', 44)
        proxy.pages.clear()
        proxy.drop_page = 2
        sync('C', fail=True)
        require(len(proxy.pages) == 2, 'proxy missed second page')
        state('C', 9)
        require(not disk_rows(home / 'C.db'), 'part of interrupted catch-up became visible')
        proxy.pages.clear()
        proxy.drop_page = None
        sync('C')
        require(len(proxy.pages) >= 2 and all(p['through'] == 44 for p in proxy.pages),
                'catch-up did not paginate through a fixed horizon')
        commits = [c for page in proxy.pages for c in page['commits']]
        require([c['seq'] for c in commits] == list(range(10, 45)), 'overlap or gap across pages')
        converge(44, rows)
        print('ok  offline backlog, interrupted paginated catch-up')

        # The first row sorts before the duplicate, so the failure must undo a real insert.
        source = home / 'existing.db'
        first = dict(id='a', title='source', body='first', color='blue')
        last = dict(id='z', title='source', body='last', color='green')
        with contextlib.closing(sqlite3.connect(source)) as db:
            db.execute('CREATE TABLE notes(id TEXT PRIMARY KEY,title TEXT,body TEXT,color TEXT)')
            db.executemany('INSERT INTO notes VALUES (?,?,?,?)',
                           [tuple(n.values()) for n in [first, rows[0], last]])
            db.commit()
            cli('A', 'import', source, fail=True)
            state('A', 44)
            require(disk_rows(home / 'A.db') == rows, 'partial import persisted despite duplicate')
            db.execute('DELETE FROM notes WHERE id=?', (rows[0]['id'],))
            db.commit()
        original = source.read_bytes()
        cli('A', 'import', source)
        require(source.read_bytes() == original, 'import changed source database')
        state('A', 44, pending=1)
        converge(45, [first, *rows, last])
        print('ok  duplicate import rollback, batch import, all four SQLite files match at 45')


if __name__ == '__main__':
    os.environ.pop('SYNC_SCHEMA', None)
    os.environ.update(SYNC_TOKEN='local-notes-test-only', SYNC_DATASET='notes', NO_PROXY='127.0.0.1')
    with tempfile.TemporaryDirectory(prefix='notes-') as directory, proxy_server() as proxy:
        exercise(Path(directory).resolve(), proxy)
