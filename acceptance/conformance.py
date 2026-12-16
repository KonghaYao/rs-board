"""Execute the original Board conformance kit against a scratch server."""
import argparse
import collections
import json
import pathlib
from harness import client, scratch, server


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument('oracle', help='Path to upstream packages/board/dist/cli.mjs')
    ap.add_argument('binary', help='Path to Rust vb, or oracle CLI for the baseline')
    ap.add_argument('report', type=pathlib.Path, help='Where to save the official JSON report')
    args = ap.parse_args()
    with scratch() as folder:
        home = pathlib.Path(folder)
        with server(args.binary, home) as url:
            result = client(args.oracle, ['conformance', '--json'], home, url, timeout=600)
    if not result.stdout:
        raise SystemExit(f'Cannot run official conformance ({result.returncode}) {result.stderr[:1000]}')
    report = json.loads(result.stdout)
    args.report.write_text(json.dumps(report, indent=2, ensure_ascii=False) + '\n')
    by_group = collections.defaultdict(collections.Counter)
    for row in report['checks']:
        by_group[row['group']][row['status']] += 1
        if row['status'] == 'failed':
            print(f"{row['group']} | {row['name']} | {row.get('detail', '')[:500]}")
    by_group['total'] = sum(by_group.values(), collections.Counter())
    for group, counts in by_group.items():
        print(f"{group:14} {counts['passed']:3} passed {counts['failed']:3} failed {counts['skipped']:3} skipped")
    return result.returncode


if __name__ == '__main__':
    raise SystemExit(main())
