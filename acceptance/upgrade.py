"""Build a real upstream SQLite directory. Reopen it twice with Rust."""
import argparse
import json
from pathlib import Path
import sqlite3
from harness import client, server, scratch


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("oracle")
    parser.add_argument("native")
    parser.add_argument("report", type=Path)
    args = parser.parse_args()
    checks = []

    def check(name, condition):
        if not condition:
            raise AssertionError(name)
        checks.append(name)
        print("PASS", name)

    with scratch() as tmp:
        home = Path(tmp)
        data = home / 'db'
        artifact = '工单正文 — attachment\n'
        (home / 'report.txt').write_text(artifact, encoding='utf-8')

        def invoke(*words):
            out = client(args.oracle, list(words)+['--json'], home, address)
            if out.returncode:
                raise RuntimeError(f'{words[0]} {out.returncode}: {out.stderr[:200]}')
            return json.loads(out.stdout)

        with server(args.oracle, home) as address:
            post = invoke('post', 'review', 'first', '--attach', 'report.txt')['message']
            root = post['id']
            file_id = post['attachments'][0]['id']
            invoke('reply', root, 'on it')
            invoke('react', root, '👍')
            invoke('label', root, 'priority=high')
            task = invoke('tasks', 'create', 'work', 'send update')['task']['id']
            invoke('tasks', 'claim', task)
            invoke('inbox', 'add', root)
            invoke('inbox', 'mark', root)
            invoke('channels', 'create', 'empty')
            invoke('grants', 'create', '--user', 'worker', '--can', 'review=read')
            once = ('post', 'ops', 'release', '--idempotency-key', 'release-2026')
            unique = invoke(*once)
            commands = [('read', 'review'), ('read', root), ('read', task), ('tasks', 'work'),
                        ('channels',), ('grants',), ('inbox',), ('schedules', '--all'),
                        ('schemas',), ('read', 'ops')]
            snapshots = [(command, invoke(*command)) for command in commands]

        db = data / 'local.db'
        with sqlite3.connect(db) as conn:
            original = conn.execute('select count(*) from a2_events').fetchone()[0]
        conn.close()
        for suffix in ('', '-shm', '-wal'):
            path = data / ('local.db'+suffix)
            if path.exists():
                path.rename(data / ('board.db'+suffix))
        (data / 'local').rename(data / 'attachments')

        with server(args.native, home) as address:
            check('upgrade legacy directory', db.is_file() and not (data / 'board.db').exists())
            for command, expected in snapshots:
                actual = invoke(*command)
                check('same JSON for '+' '.join(command), actual == expected)
            check('repeat original idempotency key', invoke(*once) == unique)
            download = client(args.native, ['download',file_id,'-'],home,address)
            check('download old bytes', download.returncode == 0 and download.stdout == artifact)
            reply = invoke('reply', root, 'imported')['message']
            check('write after import', reply['re'] == root)

        with server(args.native, home) as address:
            thread = invoke('read', root)
            check('restart neither lost nor replayed data', [row['text'] for row in thread['replies']] == ['on it','imported'])
            check('original identity persists', thread['message']['author'] == post['author'])
            check('task claim persists', invoke('read',task)['message']['task']['state']=='claimed')
        with sqlite3.connect(db) as conn:
            check('source A2 log remains intact', conn.execute('select count(*) from a2_events').fetchone()[0] == original)
            check('SQLite integrity',conn.execute('pragma integrity_check').fetchone()[0]=='ok')
        conn.close()
    args.report.write_text(json.dumps({"passed": checks, "failed": []},indent=2)+"\n")


if __name__ == "__main__":
    main()
