"""Run the upstream inspector suites against native Axum processes."""
import argparse
import json
import pathlib
import shutil
import subprocess
import tempfile
from harness import clean_env, scratch
from cli import short_error


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument('package', type=pathlib.Path)
    ap.add_argument('binary', type=pathlib.Path)
    ap.add_argument('report', type=pathlib.Path)
    ap.add_argument('--details', type=pathlib.Path)
    ap.add_argument('--mount', type=pathlib.Path, help='Also test the shared Axum handler example')
    args = ap.parse_args()
    package = args.package.resolve(strict=True)
    binary = args.binary.resolve(strict=True)
    with scratch() as folder, tempfile.TemporaryDirectory(dir=package, prefix='.inspector-') as bridge:
        home = pathlib.Path(folder)
        env = clean_env(home)
        env.update(CI='1', NATIVE_CLI=str(binary), RAYON_NUM_THREADS='2')
        files = ['test/inspect.test.ts']
        if args.mount:
            env['NATIVE_MOUNT'] = str(args.mount.resolve(strict=True))
            files.append('test/inspect-handler.test.ts')
        dest = pathlib.Path(bridge)
        setup = dest / 'inspect-bridge.mjs'
        shutil.copyfile(pathlib.Path(__file__).with_name(setup.name), setup)
        config = dest / 'vitest.config.mjs'
        config.write_text('export default ' + json.dumps({
            'resolve': {'tsconfigPaths': True},
            'test': {'setupFiles': [str(setup)], 'testTimeout': 30000}
        }))
        out = home / 'result.json'
        proc = subprocess.run(['node', 'node_modules/vitest/vitest.mjs', 'run', *files,
                               '--config', str(config), '--reporter=json', f'--outputFile={out}'],
                              cwd=package, env=env)
        result = json.loads(out.read_text())
        if args.details:
            args.details.write_text(out.read_text())
        summary = {'exit': proc.returncode}
        for suite in result['testResults']:
            key = 'test/' + pathlib.Path(suite['name']).name
            summary[key] = []
            if suite.get('message'):
                print(short_error(suite['message'], folder, package))
            for item in suite['assertionResults']:
                row = dict(test=item['title'], status=item['status'])
                if item['failureMessages']:
                    row['error'] = short_error(item['failureMessages'][0], folder, package)
                print(row)
                summary[key].append(row)
        args.report.write_text(json.dumps(summary, indent=2, ensure_ascii=False) + '\n')
        return proc.returncode


if __name__ == '__main__':
    raise SystemExit(main())
