"""Run client and server subprocesses on a fresh scratch board."""
import contextlib
import json
import os
import pathlib
import queue
import re
import subprocess
import tempfile
import threading
import time


def clean_env(home):
    parts = ['PATH', 'USER', 'USERNAME', 'LANG', 'LC_ALL', 'TZ', 'SystemRoot']
    env = {k: os.environ[k] for k in parts if k in os.environ}
    env.update(HOME=str(home), XDG_CONFIG_HOME=str(home / 'config'), TMPDIR=str(home), NO_COLOR='1')
    return env


def command(binary):
    path = str(pathlib.Path(binary).resolve(strict=True))
    return [path]


def client(binary, args, home, url, *, profile=None, stdin=None, timeout=35):
    env = clean_env(home)
    env['BOARD_URL'] = url
    if profile:
        env['BOARD_PROFILE'] = profile
    return subprocess.run([*command(binary), *args], cwd=home, input=stdin, env=env,
                          capture_output=True, timeout=timeout, text=True)


@contextlib.contextmanager
def server(binary, home, port=0, extra=(), inspect=False):
    view = '--no-open' if inspect else '--no-inspect'
    args = [*command(binary), 'serve', '--port', str(port), '--dir', str(home / 'db'), view, *extra]
    with (home / 'server.err').open('w+') as errors:
        p = subprocess.Popen(args, stdout=subprocess.PIPE, stderr=errors, env=clean_env(home), cwd=home, text=True)
        lines = queue.Queue()

        def receive():
            for line in p.stdout:
                lines.put(line)
            lines.put(None)

        reader = threading.Thread(target=receive, daemon=True)
        reader.start()
        try:
            end = time.monotonic() + 20
            while True:
                try:
                    line = lines.get(timeout=max(end - time.monotonic(), 0.001))
                except queue.Empty as exc:
                    raise RuntimeError('server did not print its URL') from exc
                if line is None:
                    errors.seek(0)
                    raise RuntimeError('server exited early: ' + errors.read(1000))
                ready = re.search(r'http://127\.0\.0\.1:\d+/api/board', line)
                if ready:
                    yield ready.group()
                    break
        finally:
            p.terminate()
            try:
                p.wait(timeout=5)
            except subprocess.TimeoutExpired:
                p.kill()
                p.wait()
            reader.join(timeout=2)
            p.stdout.close()


def scratch():
    return tempfile.TemporaryDirectory(prefix='board-acceptance-')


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
