"""Run the same real CLI workflows against each requested client + server pair."""
import argparse
import concurrent.futures as futures
import json
from pathlib import Path
import threading
import time
from harness import client, scratch, server


def require(test, message):
    if not test:
        raise AssertionError(message)


class Session:
    def __init__(self, binary, home):
        self.binary = binary
        self.home = home

    def run(self, *args, profile=None, ok=True):
        p = client(self.binary, args, self.home, self.url, profile=profile)
        if ok and p.returncode:
            raise AssertionError(f'{args[0]} exited {p.returncode}: {p.stderr[:300]}')
        return p

    def api(self, *args, profile=None):
        p = self.run(*args, '--json', profile=profile)
        return json.loads(p.stdout)

    def post(self, channel, text, *args, profile=None):
        return self.api('post', channel, text, *args, profile=profile)['message']['id']

    def message(self, mid):
        return self.api('read', mid)['message']

    def messages(self):
        text = '同步验收 ✅\n**确认后回复**'
        mid = self.post('messages/review', text, profile='editor')
        self.api('reply', mid, '已确认', profile='reviewer')
        result = self.api('read', mid)
        root, replies = result['message'], result['replies']
        require(root['text'] == text and len(replies) == 1, 'thread body or reply count changed')
        require(replies[0]['text'] == '已确认' and replies[0]['re'] == mid, 'reply not linked to its parent')
        require(root['by']['profile'] == 'editor' and replies[0]['by']['profile'] == 'reviewer', 'profile was lost')

    def duplicate_post(self):
        def send():
            return self.post('notifications', 'package ready', '--idempotency-key', 'release-1')
        require(send() == send(), 'same operation produced a different message')
        require(len(self.api('read', 'notifications')['threads']) == 1, 'duplicate thread after retry')

    def conditional_reply(self):
        mid = self.post('discussion', 'please pick this up')
        self.run('reply', mid, 'first', '--after', mid)
        late = self.run('reply', mid, 'stale', '--after', mid, '--json', ok=False)
        require(late.returncode == 1 and json.loads(late.stderr)['reason'] == 'newer_message', 'stale reply was not refused')
        require([r['text'] for r in self.api('read', mid)['replies']] == ['first'], 'stale reply landed')

    def revision(self):
        mid = self.post('edits', 'draft')
        rev = str(self.message(mid)['revision'])
        self.run('edit', mid, 'published', '--if-revision', rev)
        late = self.run('delete', mid, '--if-revision', rev, '--json', ok=False)
        require(late.returncode == 1 and json.loads(late.stderr)['reason'] == 'revision_conflict', 'stale delete was not refused')
        current = self.message(mid)
        require(current['text'] == 'published' and not current['deleted'], 'lost the new version')
        self.run('delete', mid, '--if-revision', str(current['revision']))
        require(self.message(mid)['deleted'], 'current revision was not deleted')

    def label_search(self):
        mid = self.post('search', 'artifact 2026')
        self.run('label', mid, 'owner=editor', '--if-unset', 'owner')
        missed = self.run('label', mid, 'owner=reviewer', '--if-unset', 'owner', ok=False)
        require(missed.returncode == 1, 'overwrote a conditional label')
        self.run('react', mid, '👀')
        result = self.api('read', 'search', '--label', 'owner=editor', '--text', 'artifact')
        require([t['message']['id'] for t in result['threads']] == [mid], 'label and text search lost the post')
        require(bool(self.message(mid)['reactions']), 'reaction missing')

    def files(self):
        data = bytes(range(256)) * 13
        path = self.home / 'artifact.bin'
        path.write_bytes(data)
        mid = self.post('files', 'artifact', '--attach', str(path))
        file = self.message(mid)['attachments'][0]
        require(file['size'] == len(data) and file['name'] == path.name, 'attachment metadata')
        out = self.home / 'received.bin'
        self.run('download', file['id'], str(out))
        require(out.read_bytes() == data, 'attachment changed')

    def waiting(self):
        mid = self.post('wait', 'can you review?')
        with futures.ThreadPoolExecutor(max_workers=2) as pool:
            receiver = pool.submit(self.api, 'wait', mid, '--timeout', '8s')
            time.sleep(0.35)
            self.run('reply', mid, 'awake', profile='reader')
            event = receiver.result()['event']
        require(event['message']['text'] == 'awake', 'wait missed reply')

    def typing(self):
        mid = self.post('typing', 'what is the status?')
        self.run('typing', mid, 'drafting', '--lease', '30s', profile='reporter')
        def listing():
            return self.api('typing', 'list', 'typing')['typing']
        require(any(x['thread'] == mid and x['status'] == 'drafting' for x in listing()), 'typing status missing')
        self.run('reply', mid, 'report', profile='reporter')
        require(not listing(), 'typing status remained after reply')

    def schedules(self):
        mid = self.post('schedules', 'job')
        later = self.api('schedule', mid, 'deferred', '--in', '1h')['schedule']
        self.run('schedule', 'cancel', later['id'])
        require(not self.api('schedules', mid)['schedules'], 'canceled schedule still pending')
        self.run('schedule', mid, 'reminder', '--in', '1s')
        deadline = time.monotonic() + 8
        while time.monotonic() < deadline:
            time.sleep(0.4)
            replies = self.api('read', mid)['replies']
            if replies:
                require([r['text'] for r in replies] == ['reminder'], 'wrong scheduled reply')
                return
        raise AssertionError('reminder never arrived')

    def inbox(self):
        mid = self.post('inbox', 'ready to review', profile='editor')
        self.run('inbox', 'add', mid, profile='reviewer')
        def items():
            return [x['thread'] for x in self.api('inbox', profile='reviewer')['items']]
        require(mid in items(), 'added item missing')
        self.run('inbox', 'snooze', mid, '--until', '3h', profile='reviewer')
        require(mid not in items(), 'snoozed item visible in active inbox')
        self.run('inbox', 'unsnooze', mid, profile='reviewer')
        require(mid in items(), 'unsnoozed item missing')
        self.run('inbox', 'remove', mid, profile='reviewer')
        require(mid not in items(), 'removed item retained')

    def batch(self):
        plan = self.home / 'plan.json'
        plan.write_text(json.dumps([{'key': 'build', 'text': 'build release'},
                                    {'text': 'publish', 'needs': [{'key': 'build'}]}]))
        for _ in range(2):
            self.run('tasks', 'create', 'plan', '--file', str(plan), '--idempotency-key', 'batch-1')
        tasks = [t['message'] for t in self.api('tasks', 'plan')['tasks']]
        require(len(tasks) == 2, 'repeated plan must not add duplicate tasks')
        build, publish = tasks
        require(publish['task']['needs'] == [build['id']] and publish['task']['state'] == 'waiting', 'dependency missing')
        self.run('tasks', 'claim', build['id'])
        self.run('tasks', 'complete', build['id'], 'ready to publish')
        require(self.message(publish['id'])['task']['state'] == 'ready', 'dependent task was not released')

    def claim_contest(self):
        task = self.api('tasks', 'create', 'workers', 'build once')['task']['id']
        barrier = threading.Barrier(4)
        def compete(n):
            barrier.wait(timeout=5)
            return self.run('tasks', 'claim', task, '--json', profile=f'worker-{n}', ok=False)
        with futures.ThreadPoolExecutor(max_workers=4) as pool:
            results = list(pool.map(compete, range(4)))
        codes = [p.returncode for p in results]
        require(sorted(codes) == [0, 1, 1, 1], f'expected one winning claimant, got exits {codes}')
        winner = f'worker-{codes.index(0)}'
        claim = json.loads(results[codes.index(0)].stdout)['claim']
        require('token' not in claim and claim['epoch'] > 0, 'bad claim output')
        self.run('tasks', 'renew', task, profile=winner)
        self.run('tasks', 'complete', task, 'single build', profile=winner)
        state = self.message(task)['task']
        require(state['state'] == 'completed' and state['result'] == 'single build', 'winning result missing')

    def save(self):
        self.mid = self.post('durable', 'saved')
        self.run('reply', self.mid, 'survived')

    def load(self):
        item = self.api('read', self.mid)
        require(item['message']['text'] == 'saved' and [r['text'] for r in item['replies']] == ['survived'], 'persisted values changed')


def workflow(runner, host):
    results = {}
    def check(name, function):
        try:
            function()
            results[name] = {'status': 'passed'}
        except Exception as error:
            results[name] = {'status': 'failed', 'detail': f'{type(error).__name__} {str(error)[:350]}'.replace(str(home), '<tmp>')}
        print(name, results[name], flush=True)
    with scratch() as folder:
        home = Path(folder)
        driver = Session(runner, home)
        with server(host, home) as driver.url:
            for case in (driver.messages, driver.duplicate_post, driver.conditional_reply, driver.revision,
                         driver.label_search, driver.files, driver.waiting, driver.typing, driver.schedules,
                         driver.inbox, driver.batch, driver.claim_contest):
                check(case.__name__, case)
            try:
                driver.save()
            except Exception as error:
                results['restart'] = {'status': 'failed', 'detail': f'prepare restart: {str(error)[:200]}'}
        if 'restart' not in results:
            with server(host, home) as driver.url:
                check('restart', driver.load)
    return results


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument('report', type=Path)
    ap.add_argument('--native', type=Path, help='Rust vb executable')
    ap.add_argument('--oracle', type=Path, help='Upstream dist/cli.mjs')
    args = ap.parse_args()
    endpoints = {'rust': args.native, 'upstream': args.oracle}
    endpoints = {k:v for k,v in endpoints.items() if v}
    if not endpoints:
        ap.error('supply --native, --oracle or both')
    runs = {}
    for client_name, runner in endpoints.items():
        for server_name, host in endpoints.items():
            name = f'{client_name} client, {server_name} server'
            print(name, flush=True)
            try:
                runs[name] = workflow(runner, host)
            except Exception as error:
                runs[name] = {'start-server': {'status': 'failed', 'detail': f'{type(error).__name__}: {error}'[:400]}}
            args.report.write_text(json.dumps(runs, indent=2, ensure_ascii=False) + '\n')
    return any(step['status'] != 'passed' for row in runs.values() for step in row.values())


if __name__ == '__main__':
    raise SystemExit(main())
