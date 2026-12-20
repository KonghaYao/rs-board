"""Large, real-process Notes sync. Set CARGO_TARGET_DIR if needed.
cargo build --release --locked -p sqlite-sync --bins
python3 acceptance/sqlite_scale.py 1000000
"""
import contextlib
import hashlib
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time

ROOT = Path(__file__).resolve().parents[1]
BIN = Path(os.environ.get('CARGO_TARGET_DIR', ROOT / 'target')).resolve() / 'release'
KEEP = 16
TOKEN = 'only-for-synthetic-scale-test'


def binary(name):
    return BIN / (name + ('.exe' if os.name == 'nt' else ''))


def check(ok, message):
    if not ok:
        raise AssertionError(message)


def peak(pid):
    try:
        for line in Path(f'/proc/{pid}/status').read_text().splitlines():
            if line.startswith('VmHWM:'):
                return int(line.split()[1])
    except OSError:
        pass
    return 0


def run(home, n):
    env = dict(os.environ, SYNC_TOKEN=TOKEN, SYNC_DATASET='notes', SYNC_RETAIN_COMMITS=str(KEEP))
    env.pop('SYNC_SCHEMA', None)

    def sql(file, query):
        with contextlib.closing(sqlite3.connect(home / file)) as conn:
            return conn.execute(query).fetchone()[0]

    def cli(device, *args, fail=False):
        start = time.monotonic()
        with subprocess.Popen([binary('notes'), home / device, *args], env=env,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as p:
            rss = [0]

            def sample():
                while p.poll() is None:
                    rss[0] = max(rss[0], peak(p.pid))
                    time.sleep(.025)

            monitor = threading.Thread(target=sample, daemon=True)
            monitor.start()
            out, err = p.communicate(timeout=1200)
            monitor.join()
            check(p.returncode == (1 if fail else 0), (args, err, out))
            result = err.strip() if fail else json.loads(out)
        print(device, args[0], round(time.monotonic() - start, 3), 's',
              rss[0], 'KiB', result, flush=True)
        return result

    with contextlib.closing(sqlite3.connect(home / 'source')) as db:
        db.execute('CREATE TABLE notes(id TEXT PRIMARY KEY,title TEXT,body TEXT,color TEXT)')
        db.executemany('INSERT INTO notes VALUES (?,?,?,?)',
                       ((f'{i:08}', 'title', 'x' * 128, 'blue') for i in range(n)))
        db.commit()
    report = cli('a', 'import', home / 'source')
    check(report['rows'] == n and report['batches'] > KEEP, 'incorrect batching')
    with subprocess.Popen([binary('syncd'), home / 'server', '127.0.0.1:0'],
                          env=env, stdout=subprocess.PIPE, text=True) as server:
        try:
            url = server.stdout.readline().strip()
            check(url.startswith('http://127.0.0.1:'), 'server failed')
            status = cli('a', 'sync', url)
            check(status == dict(cursor=report['batches'], pending=0, conflicts=0), 'upload incomplete')
            for device in 'bc':
                check(cli(device, 'sync', url) == status, 'bootstrap failed')
            cli('b', 'set', '00000000', 'title', 'from-b')
            cli('c', 'set', '00000000', 'color', 'from-c')
            cli('b', 'sync', url)
            cli('c', 'sync', url)
            for device in 'abc':
                check(cli(device, 'sync', url) == dict(cursor=report['batches'] + 2, pending=0,
                                                     conflicts=0), 'did not converge')
            stats = {t: sql('server', f'SELECT count(*) FROM _sync_{t}') for t in
                     ('commits', 'versions', 'receipts', 'shadow')}
            print('server peak KiB', peak(server.pid), stats, flush=True)
            check(stats['commits'] == KEEP + 1 and stats['receipts'] <= KEEP
                  and stats['versions'] <= KEEP * 1024, 'history not pruned')
        finally:
            server.kill()
            server.wait()
    expected = hashlib.sha256()
    for i in range(n):
        expected.update(repr((f'{i:08}', 'title' if i else 'from-b', 'x'*128,
                              'blue' if i else 'from-c')).encode())
    for file in ['a', 'b', 'c', 'server']:
        digest = hashlib.sha256()
        with contextlib.closing(sqlite3.connect(home / file)) as db:
            for row in db.execute('SELECT id,title,body,color FROM notes ORDER BY id'):
                digest.update(repr(row).encode())
            check(digest.digest() == expected.digest(), f'{file} row digest mismatch')
            used = db.execute('SELECT (page_count-freelist_count)*page_size FROM '
                              'pragma_page_count,pragma_freelist_count,pragma_page_size').fetchone()[0]
        print(file, n, 'rows', used, 'live bytes', digest.hexdigest(), flush=True)


if __name__ == '__main__':
    with tempfile.TemporaryDirectory(prefix='notes-scale-') as folder:
        run(Path(folder), int(sys.argv[1]) if len(sys.argv) > 1 else 100000)
