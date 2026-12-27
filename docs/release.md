# 构建与发布

在仓库根执行 `mise trust`、`mise install` 和 `mise run ci`。构建机需要 Python 3 及平台 C 编译工具，Windows 使用 MSVC。Linux 发行二进制采用静态 musl。Ubuntu 的本机打包示例如下。

```sh
sudo apt-get install musl-tools
mise exec -- rustup target add x86_64-unknown-linux-musl
VB_TARGET=x86_64-unknown-linux-musl mise run package
```

[CI](../.github/workflows/ci.yml) 在拉取请求、推送到 `main` 和手动运行时检查四个平台。功能分支通过拉取请求触发检查，避免一次提交重复执行。每台 runner 都执行 Rust 格式检查、Clippy、工作区全 feature 测试、文档测试、`mise run check-features` 的 feature 矩阵检查及 DSH 插件测试。

`check-features` 覆盖的矩阵包括：`rs-board` 的 `--no-default-features`、默认、`local`、`postgres` 和 `inspector`；`board-store` 的 `--no-default-features` 与 `postgres` 及其测试；`board-cli --lib --no-default-features`；以及 `board-server --no-default-features --test embedding`。根 `rs-board` 的 `--no-default-features` 不编译 SQLx，`local` 只引入 SQLite 驱动（无 PostgreSQL、无 SQLx TLS feature），`postgres` 才加入 PostgreSQL 驱动；当前 workspace 依赖关闭了 SQLx 默认 feature，未启用 `macros` 或任何 TLS feature。

存储、HTTP、文件系统 I/O 全部使用 Tokio 异步接口，`board-server` 不使用 `spawn_blocking`，生产代码不使用同步文件 API 或 `reqwest::blocking`。SQLx 0.9.1 驱动 SQLite 与 PostgreSQL，不使用 `query!`/`query_as!` 编译期宏，因此 CI 不需要数据库即可编译；运行时按既有表结构执行 `CREATE TABLE IF NOT EXISTS`，不生成或执行迁移文件，也没有 `_sqlx_migrations`。SQLite 每个 Store 使用单连接池（WAL、`synchronous=NORMAL`、5 秒 `busy_timeout`、`BEGIN IMMEDIATE`、对错误码 5/6 的 5–320 毫秒有界退避且不重跑闭包）；PostgreSQL 连接池默认最多 4 个连接、10 秒获取超时，使用 JSONB/BYTEA、事务级 advisory schema 锁和 `SELECT ... FOR UPDATE`，默认不启用 TLS。SQLx 的 `migrate` 模块是 `sqlx-core` 的非可选依赖所启用，但本代码不调用迁移 API，也不读取或创建迁移表。

Provider 网络阶段与事务边界遵循 [第三方同步](providers.md) 的约定：webhook 在短读后异步 `prepare`、保存附件，再用短事务应用；来源读取在短读准备后异步 `resolve`，follow-up 写入新的短事务；出站投递先在短事务领取租约，事务外读取附件并发送 HTTP，再以短事务 `settle`；输入状态在事务提交后发送。`board-server` 的 `EmbeddedBoard` 事务守卫只允许同步纯状态命令和宿主 SQL，禁止在其中等待外部 I/O 或重入同一块板。

### PostgreSQL 集成测试

网络测试使用本地 mock，不访问外网。PostgreSQL 集成测试由 `BOARD_TEST_POSTGRES_URL` 显式开启：未设置该变量时，相关测试会打印 skipped 并直接返回，不能视为已连接 PostgreSQL 验证。当前 GitHub Actions 工作流不提供 PostgreSQL service，也未设置该变量，因此 CI 对这些测试只保证编译通过并执行跳过路径。要在本地或带 PostgreSQL 的环境中真正运行，先设置连接串（不带 TLS 要求）并执行：

```sh
export BOARD_TEST_POSTGRES_URL=postgres://user:password@127.0.0.1/rs_board_test
cargo test --locked -p board-store --features postgres
cargo test --locked -p board-server --all-features
```

`mise run test-postgres` 也会依次运行这两组测试；未设置 `BOARD_TEST_POSTGRES_URL` 时 PostgreSQL 相关测试会按上述方式跳过，其余测试照常运行。不要在 CI 中把该变量指向不可用的数据库，否则测试会真实失败。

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
2. 在该提交创建并推送 `v*` 标签。例如，版本为 0.93.0 时运行 `git tag -a v0.93.0 -m "rs-board 0.93.0"` 和 `git push origin v0.93.0`。
3. [Release](../.github/workflows/release.yml) 对标签指向的提交再次调用完整 CI。四个构建均通过后，发布作业下载各自已测试的 ZIP，使用 GitHub Actions 自带的仓库令牌创建 Release，同时上传四个 ZIP 和 `SHA256SUMS`。构建作业只有读取仓库内容的权限。
4. 在 Release 页面核对提交与标签，下载文件后运行 `sha256sum -c SHA256SUMS`，或使用 PowerShell 的 `Get-FileHash -Algorithm SHA256` 校验对应包。

在仓库设置中启用 Actions。公开发布使用仓库内置的 GitHub token，发布作业需要 `contents: write`。GitHub 工作流不使用第三方业务平台令牌。当前流程没有 macOS 公证和 Windows 代码签名。
