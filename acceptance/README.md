# Projects 浏览器验收

两个脚本都使用真实的 `vb`、临时 SQLite 目录和随机回环端口。浏览器负责操作，CLI 读回结果。先准备 Python 3 和 Chromium，在仓库根目录执行。

```sh
cargo build --locked --release --bin vb
python3 -m pip install playwright
python3 -m playwright install chromium
python3 acceptance/projects_browser.py target/release/vb
python3 acceptance/projects_workflow.py target/release/vb --screenshots target/projects-workflow
```

可追加 `--browser /path/to/chromium` 指定已安装的浏览器。Windows 下使用 `target/release/vb.exe`。省略 `--screenshots` 只执行断言。

- `projects_browser.py` 覆盖编辑、规则、共享、同名项目间移动、附件下载、归档和恢复。
- `projects_workflow.py` 重放[项目协作图解](../docs/projects-workflow.md)，从 QA 报告缺陷到交付报告，并在重启后用窄屏搜索和下载。开发和 QA 是同一账号下的两种发言身份。

不同账号的权限、持久化和并发版本由服务端测试覆盖。Rust SDK 同时验证进程内调用和 HTTP 传输。

```sh
cargo test --locked -p board-server --test projects
cargo test --locked -p rs-board --all-features --test sdk
```
