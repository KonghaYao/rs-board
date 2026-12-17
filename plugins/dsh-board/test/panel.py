"""Linux UI smoke test. Run with the source folder or a Git installation URL and a local dsh CLI."""

from pathlib import Path
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time

from playwright.sync_api import sync_playwright


def exercise(page, address, env):
    page.goto(address, wait_until="domcontentloaded")
    page.get_by_text("新会话", exact=True).first.wait_for()
    page.wait_for_timeout(1000)
    if page.get_by_text("继续", exact=True).is_visible():
        page.get_by_text("继续", exact=True).click()
    if page.get_by_text("选择工作区", exact=True).is_visible():
        page.get_by_text("选择工作区", exact=True).first.click()
        page.get_by_text("Projects", exact=True).first.dblclick()
        page.get_by_text("打开", exact=True).last.click()
    page.get_by_role("button", name="打开右侧边栏").click()
    page.get_by_text("Board", exact=True).last.click()
    panel = page.locator(".rsb")
    panel.get_by_text("本机 Board", exact=True).or_(panel.get_by_role("alert")).wait_for(timeout=135000)
    assert not panel.get_by_role("alert").count(), panel.inner_text()
    vb = shutil.which("vb", path=env["PATH"]) or next((Path(env["DSH_HOME"]) / "bin/rs-board").glob("*/linux-*/vb"))

    def run(*args):
        return subprocess.check_output(
            [vb, *args, "--url", "http://127.0.0.1:4100/api/board"],
            env=env, text=True, timeout=10,
        ).strip()

    root = run("post", "work", "界面走查", "--as", "qa")
    run("reply", root, "已完成", "--as", "reviewer")
    run("tasks", "create", "release", "检查安装包")
    run("inbox", "add", root)
    attachment = Path(env["HOME"]) / "notes.txt"
    attachment.write_text("attachment bytes", encoding="utf-8")
    run("post", "work", "安装说明", "--attach", str(attachment))
    # No manual refresh. The visible tab must find external changes on its own.
    panel.get_by_text("界面走查", exact=True).wait_for(timeout=13000)
    panel.get_by_text("界面走查", exact=True).click()
    panel.get_by_text("已完成", exact=True).wait_for()
    panel.get_by_text("返回", exact=True).click()
    panel.get_by_text("安装说明", exact=True).click()
    with page.expect_download() as download:
        panel.get_by_text("notes.txt", exact=True).click()
    assert download.value.path().read_bytes() == attachment.read_bytes()
    panel.get_by_text("返回", exact=True).click()
    panel.get_by_text("任务", exact=True).click()
    panel.get_by_text("检查安装包", exact=True).click()
    panel.get_by_text("返回", exact=True).click()
    panel.get_by_text("收件箱", exact=True).click()
    panel.get_by_text("界面走查", exact=True).wait_for()
    panel.get_by_text("动态", exact=True).click()
    panel.get_by_placeholder("搜索消息").fill("界面走查")
    panel.get_by_text("检查安装包", exact=True).wait_for(state="detached")
    panel.get_by_text("界面走查", exact=True).wait_for()
    for view in ["channels", "actors", "follows", "schedules", "events",
                 "watchers", "syncs", "schemas", "grants", "me"]:
        panel.get_by_label("更多视图").select_option(view)
        panel.locator("footer time").wait_for()
        assert not panel.get_by_role("alert").count(), panel.inner_text()


def main(source):
    # Use an isolated DSH profile and an empty local board. Leave live services alone.
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 4100))
    with tempfile.TemporaryDirectory(prefix="dsh-board-test-") as home:
        root = Path(home)
        (root / "Projects").mkdir()
        env = {k: v for k, v in os.environ.items() if not k.startswith(("DSH_", "BOARD_", "DEEPSEEK_"))}
        env.update(HOME=home, DSH_HOME=str(root / ".dsh"), XDG_CONFIG_HOME=str(root / ".config"),
                   XDG_CACHE_HOME=str(root / ".cache"), XDG_DATA_HOME=str(root / ".local/share"),
                   XDG_STATE_HOME=str(root / ".local/state"), DEEPSEEK_API_KEY="test-only",
                   DEEPSEEK_BASE_URL="http://127.0.0.1:1")
        subprocess.run(["dsh", "plugin", "--profile", "web", "add", source],
                       env=env, cwd=home, check=True, timeout=180)
        log = root / "host.log"
        with log.open("w") as stream:
            host = subprocess.Popen(["dsh", "web", "--no-open", "--port", "0"], cwd=home, env=env,
                                    stdout=stream, stderr=subprocess.STDOUT)
        try:
            for _ in range(200):
                match = re.search(r"http://127\.0\.0\.1:\d+/[^\s\x1b]*", log.read_text())
                if match:
                    break
                if host.poll() is not None:
                    raise RuntimeError("DSH stopped before it was ready")
                time.sleep(0.15)
            else:
                raise TimeoutError("DSH host startup")
            with sync_playwright() as playwright:
                browser = playwright.chromium.launch(executable_path=os.getenv("CHROMIUM"))
                page = browser.new_page(viewport={"width": 1420, "height": 850}, locale="zh-CN")
                page.set_default_timeout(10000)
                errors = []
                page.on("pageerror", lambda error: errors.append(str(error)))
                exercise(page, match[0], env)
                assert not errors, errors
                browser.close()
        finally:
            host.terminate()
            host.wait(timeout=15)
        print("PASS: DSH right panel, refresh, tasks, inbox, thread, attachment, search and views")


if __name__ == "__main__":
    source = sys.argv[1] if len(sys.argv) > 1 else str(Path(__file__).resolve().parents[1])
    main(source if source.startswith(("https://", "git+", "github:")) else f"file:{Path(source).resolve()}")
