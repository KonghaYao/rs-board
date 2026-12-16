"""Run the upstream subprocess suites with a different executable, without editing tests."""
import argparse
import collections
import json
import pathlib
import os
import re
import subprocess
from harness import clean_env, scratch

HERE = pathlib.Path(__file__).resolve().parent


def short_error(text, folder, package):
    clean = re.sub(r'\x1b\[[0-9;]*m', '', text).replace(folder, '<tmp>').replace(str(package), '<package>')
    clean = re.sub(r'eyJ[A-Za-z0-9_.-]{30,}', '<jwt>', clean)
    return clean.split('\n    at ')[0].strip()[:750]


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument('package', type=pathlib.Path, help='Upstream packages/board directory, installed and built')
    ap.add_argument('binary', type=pathlib.Path, help='Rust vb executable')
    ap.add_argument('report', type=pathlib.Path)
    ap.add_argument('--files', nargs='+', help='Override automatic CLI suite discovery to run a subset')
    ap.add_argument('--filter', help='Vitest testNamePattern')
    ap.add_argument('--workers', default='3')
    ap.add_argument('--details', type=pathlib.Path, help='Local debugging only. Raw Vitest output is private.')
    args = ap.parse_args()
    package = args.package.resolve(strict=True)
    candidates = sorted((package / 'test').glob('*.test.ts'))
    suites = args.files or [str(p.relative_to(package)) for p in candidates
                             if "from './cli-harness.ts'" in p.read_text()]
    with scratch() as folder:
        home = pathlib.Path(folder)
        invocations = home / 'vb.jsonl'
        invocations.touch()
        out = home / 'tests.json'
        env = clean_env(home)
        env.update(NODE_OPTIONS=f'--require="{HERE}/spawn-cli.cjs"', CI='1',
                   VB_INVOCATIONS=str(invocations), NATIVE_CLI=str(args.binary.resolve(strict=True)),
                   ORACLE_PACKAGE=str(package), RAYON_NUM_THREADS='2')
        cmd = ['node', 'node_modules/vitest/vitest.mjs', 'run', '--reporter=json',
               f'--outputFile={out}', f'--maxWorkers={args.workers}', *suites]
        if args.filter:
            cmd += ['-t', args.filter]
        proc = subprocess.run(cmd, cwd=package, env=env)
        if not out.is_file():
            raise SystemExit(f'No Vitest report, exit {proc.returncode}')
        tests = json.loads(out.read_text())
        if args.details:
            args.details.write_text(out.read_text())
        calls = collections.Counter(tuple(json.loads(line)) for line in invocations.read_text().splitlines())
        suites_report = {}
        total = collections.Counter()
        attributed = set()
        for suite in tests['testResults']:
            file = pathlib.Path(suite['name']).name
            covered = []
            other = collections.Counter()
            for case in suite['assertionResults']:
                name = case['title']
                n = calls[(file, name)]
                status = case['status']
                if n == 0:
                    other[status] += 1
                    continue
                attributed.add((file, name))
                total[status] += 1
                row = dict(test=name, status=status, launches=n)
                if case['failureMessages']:
                    row['error'] = short_error(case['failureMessages'][0], folder, package)
                covered.append(row)
            suites_report[file] = dict(covered=covered, without_subprocess=other)
            if suite.get('message'):
                suites_report[file]['suite_error'] = short_error(suite['message'], folder, package)
            print(file, dict(collections.Counter(c['status'] for c in covered)), 'other', dict(other))
        unmatched = sum(n for key, n in calls.items() if key not in attributed)
        summary = dict(replaced_processes=sum(calls.values()), outside_named_tests=unmatched, matched_checks=total,
                       vitest_counts={k:v for k,v in tests.items() if k.startswith('num')},
                       suites=suites_report, exit=proc.returncode)
        print('Subprocess checks:', dict(total), 'launches:', sum(calls.values()))
        args.report.write_text(json.dumps(summary, indent=2, ensure_ascii=False) + '\n')
        if not total:
            raise SystemExit(f'No subprocess tests could be attributed. Driver saw {len(calls)} keys: {list(calls)[:3]}')
        return proc.returncode


if __name__ == '__main__':
    raise SystemExit(main())
