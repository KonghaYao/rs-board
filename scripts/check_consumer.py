"""Run a Rust application outside this checkout against the SDK path, Git tag or commit."""

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile


ROOT = Path(__file__).resolve().parents[1]
APP = ROOT / "acceptance" / "rust-consumer"
REPOSITORY = "https://github.com/KonghaYao/rs-board"


def quoted(value: str) -> str:
    # JSON quoting also escapes Windows separators in a TOML basic string.
    return json.dumps(value, ensure_ascii=False)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--git", metavar="URL", const=REPOSITORY, nargs="?",
        help="Git repository (default for --rev or --tag: %(const)s)",
    )
    selector = parser.add_mutually_exclusive_group()
    selector.add_argument("--tag", help="Git tag to test (default with --git: v0.90.0)")
    selector.add_argument("--rev", metavar="SHA", help="Test an exact commit instead of a tag")
    parser.add_argument(
        "--postgres", action="store_true",
        help="Also test a fresh PostgreSQL database specified by BOARD_TEST_POSTGRES",
    )
    args = parser.parse_args()

    manifest = (APP / "Cargo.toml").read_text(encoding="utf-8")
    git = args.git or args.rev or args.tag
    if git:
        reference = (
            f"rev = {quoted(args.rev)}"
            if args.rev
            else f"tag = {quoted(args.tag or 'v0.90.0')}"
        )
        dependency = f"git = {quoted(args.git or REPOSITORY)}, {reference}"
    else:
        dependency = f"path = {quoted(str(ROOT))}"
    manifest = manifest.replace('path = "../.."', dependency, 1)
    env = os.environ.copy()
    target = Path(env.get("CARGO_TARGET_DIR", ROOT / "target")).resolve()
    env.update(CARGO_TARGET_DIR=str(target), CARGO_PROFILE_DEV_DEBUG="0", CARGO_INCREMENTAL="0")

    with tempfile.TemporaryDirectory(prefix="rs-board-consumer-") as tmp:
        app = Path(tmp)
        shutil.copytree(APP / "src", app / "src")
        shutil.copyfile(APP / "Cargo.lock", app / "Cargo.lock")
        (app / "Cargo.toml").write_text(manifest, encoding="utf-8")
        # A Git dependency has a different source in Cargo.lock. Let Cargo
        # resolve it in this disposable directory only.
        command = ["cargo", "run"]
        if not git:
            command.append("--locked")
        if args.postgres:
            command.extend(["--features", "postgres", "--", "--postgres"])
        return subprocess.run(command, cwd=app, env=env).returncode


if __name__ == "__main__":
    raise SystemExit(main())
