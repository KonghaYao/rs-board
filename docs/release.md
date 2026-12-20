# 构建与发布

在仓库根执行 `mise trust`、`mise install` 和 `mise run ci`。构建机需要 Python 3 及平台 C 编译工具，Windows 使用 MSVC。Linux 发行二进制采用静态 musl。Ubuntu 的本机打包示例如下。

```sh
sudo apt-get install musl-tools
mise exec -- rustup target add x86_64-unknown-linux-musl
VB_TARGET=x86_64-unknown-linux-musl mise run package
```

[CI](../.github/workflows/ci.yml) 在拉取请求、推送到 `main` 和手动运行时检查四个平台。功能分支通过拉取请求触发检查，避免一次提交重复执行。每台 runner 都执行 Rust 格式检查、Clippy、工作区测试、文档测试、可选特性检查及 DSH 插件测试。Linux AMD64 还会运行独立的 SDK 消费应用。

[Release](../.github/workflows/release.yml) 在推送 `v*` 标签时以 `release: true` 调用同一个工作流。仅此时安装 Linux musl 工具链、构建发布版 `vb`、打包 ZIP、解压实测并上传以下产物。

| Runner | Rust 目标 | 产物 |
| --- | --- | --- |
| macos-15 | aarch64-apple-darwin | rs-board-macos-arm64.zip |
| ubuntu-24.04 | x86_64-unknown-linux-musl | rs-board-linux-amd64.zip |
| ubuntu-24.04-arm | aarch64-unknown-linux-musl | rs-board-linux-arm64.zip |
| windows-2025 | x86_64-pc-windows-msvc | rs-board-windows-amd64.zip |

打包会在解压后检查 `vb mcp --help`，多进程协议测试由 workspace 测试执行。

## 发版步骤

1. 在主分支核对工作区版本和锁文件。等待待发布提交的四平台 CI 全部成功。
2. 在该提交创建并推送 `v*` 标签。例如，版本为 0.90.0 时运行 `git tag -a v0.90.0 -m "rs-board 0.90.0"` 和 `git push origin v0.90.0`。
3. [Release](../.github/workflows/release.yml) 对标签指向的提交再次调用完整 CI。四个构建均通过后，发布作业下载各自已测试的 ZIP，使用 GitHub Actions 自带的仓库令牌创建 Release，同时上传四个 ZIP 和 `SHA256SUMS`。构建作业只有读取仓库内容的权限。
4. 在 Release 页面核对提交与标签，下载文件后运行 `sha256sum -c SHA256SUMS`，或使用 PowerShell 的 `Get-FileHash -Algorithm SHA256` 校验对应包。

在仓库设置中启用 Actions。公开发布使用仓库内置的 GitHub token，发布作业需要 `contents: write`。GitHub 工作流不使用第三方业务平台令牌。当前流程没有 macOS 公证和 Windows 代码签名。
