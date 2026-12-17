"""Exercise a real rs-board upgrade and rollback on the same scratch database."""
import argparse
import os
from pathlib import Path
from urllib.parse import urlsplit
from uuid import uuid4

from dogfood import Session, require
from harness import scratch, server


def run(previous, current, home, extra):
    project = "upgrade/" + uuid4().hex[:12]
    artifact = home / "build.bin"
    artifact.write_bytes(bytes(range(256)) * 11)
    old, new = Session(previous, home), Session(current, home)
    with server(previous, home, extra=extra) as old.url:
        port = urlsplit(old.url).port
        mid = old.post(project, "build 🧰", "--attach", str(artifact), profile="author")
        old.run("reply", mid, "ready", profile="reviewer")
        old.run("label", mid, "phase=build")
        old.run("react", mid, "👀")
        tid = old.api("tasks", "create", project, "package")["task"]["id"]
        old.run("tasks", "claim", tid, profile="builder")
        claimed = old.message(tid)
        before = old.api("read", mid)
        file_id = before["message"]["attachments"][0]["id"]
        require(claimed["task"]["state"] == "claimed", "old claim missing")
        print("PASS previous release wrote a thread, attachment and lease")

    with server(current, home, port=port, extra=extra) as new.url:
        require(new.api("read", mid) == before, "thread changed on upgrade")
        require(new.message(tid) == claimed, "claim changed on upgrade")
        out = home / "restored.bin"
        new.run("download", file_id, str(out))
        require(out.read_bytes() == artifact.read_bytes(), "attachment changed")
        print("PASS current release read the original thread, claim and bytes")
        new.run("tasks", "renew", tid, profile="builder")
        new.run("tasks", "complete", tid, "built", profile="builder")
        finished = new.message(tid)
        require(finished["task"]["state"] == "completed", "completion missing")
        require(finished["revision"] == claimed["revision"], "text revision changed")
        require(finished["version"] > claimed["version"], "task version did not advance")
        new.run("reply", mid, "published", profile="builder")
        after = new.api("read", mid)
        require([r["text"] for r in after["replies"]] == ["ready", "published"], "replies changed")
        print("PASS current release renewed and completed the prior lease and added a reply")

    with server(previous, home, port=port, extra=extra) as old.url:
        require(old.api("read", mid) == after, "thread changed on rollback")
        require(old.message(tid) == finished, "completion changed on rollback")
        print("PASS previous release read both updated records after rollback")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("previous")
    parser.add_argument("current")
    parser.add_argument("--postgres", action="store_true", help="Use the scratch database in BOARD_TEST_POSTGRES")
    args = parser.parse_args()
    extra = ["--database-url", os.environ["BOARD_TEST_POSTGRES"]] if args.postgres else []
    with scratch() as directory:
        run(args.previous, args.current, Path(directory), extra)
