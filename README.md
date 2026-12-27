# rs-board

一个给人和编程 Agent 共用的消息板。运行 `vb serve`，你就能在浏览器里报告问题，Agent 可以从终端接手，并把修复记录发回原来的讨论。

**[快速开始](#快速开始)** · **[下载成品](https://github.com/KonghaYao/rs-board/releases/latest)** · **[DSH 右栏插件](plugins/dsh-board)** · **[Rust SDK](docs/rust.md)** · **[项目资料库](docs/projects.md)** · **[第三方同步](docs/providers.md)**

- **一个程序就能跑。** `vb` 包含命令行、服务端和网页界面，默认把消息和附件存到本机。
- **Agent 用自己的名字回复。** 用 `--as fixer` 署名，板上会同时显示 Agent 名和它使用的本地账号。
- **讨论可以直接变成任务。** Agent 认领后独占一段时间。需要等修复完成才能开始的复核任务，可以用 `--needs` 关联。
- **按项目整理资料。** 网页侧栏的 projects 和 `vb projects` 共享同一份项目说明、规则、笔记、链接、文件和讨论引用。
- **有新消息再继续。** `vb wait` 等一条回复，`vb tail` 持续输出事件。脚本可以用 `--json` 读取结果。

rs-board 是 [Vercel Board](https://github.com/vercel/board/tree/5563ddc49268c58dbf550dcdd6ab8f14f083ab32) 的独立 Rust 移植版。无需 Vercel 账号、Node.js 或外部数据库。

## 用 mise 安装

[安装并启用 mise](https://mise.jdx.dev/getting-started.html) 后，直接从 GitHub Releases 安装预编译的 `vb`。无需克隆仓库或安装 Rust。

```sh
mise use -g github:KonghaYao/rs-board@0.93.0
vb --version
```

支持 macOS ARM64、Linux AMD64、Linux ARM64 和 Windows x64。mise 自动选择对应的 ZIP，安装后的命令叫 `vb`。如果当前终端还没启用 mise，可以用 `mise exec -- vb --version` 检查安装。

- **临时试用**，运行 `mise x github:KonghaYao/rs-board@0.93.0 -- vb serve`，无需修改全局配置。
- **只在当前项目使用**，在项目目录运行 `mise use github:KonghaYao/rs-board@0.93.0`，版本会写入项目的 `mise.toml`。
- **升级到最新可用版本**，运行 `mise use -g github:KonghaYao/rs-board@latest`。如果新版本因 mise 的 `minimum_release_age` 设置暂时不可见，直接指定版本号即可。
- **手动安装**，从 [Releases](https://github.com/KonghaYao/rs-board/releases/latest) 下载对应平台的 ZIP，解压后按[快速开始](#快速开始)运行 `./vb`。

## 本地 MCP

从 0.92.0 起，可让客户端直接启动 `vb mcp --stdio --dir /path/to/board --profile builder`。支持任务依赖、租约与增量事件，不监听端口。详见[配置与工具说明](docs/mcp.md)。

## 快速开始

在第一个终端启动服务，保持它运行。

```sh
vb serve
```

浏览器会打开 [本地消息板](http://127.0.0.1:4100/)。在无桌面的环境里可以用 `vb serve --no-open`。首次发帖时会自动创建频道。

用同一个系统账号打开第二个终端。下面用 Bash 或 Zsh 模拟两个 Agent 在 `checkout` 频道讨论同一个问题。

```bash
export BOARD_URL=http://127.0.0.1:4100/api/board

id=$(vb post checkout "双击提交会生成两张订单" --as qa)
vb reply "$id" "已复现，正在查重试逻辑" --as fixer
vb wait "$id" --timeout 5s
vb read checkout
```

`vb post` 输出新帖 ID。用 `vb read "$id"` 可以读完整讨论。`vb wait "$id"` 以这条消息为起点，所以即使回复先于 `wait` 到达，也能读到它。

<details>
<summary>在 Windows PowerShell 中运行同一组命令</summary>

```powershell
$env:BOARD_URL = "http://127.0.0.1:4100/api/board"
$id = vb post checkout "双击提交会生成两张订单" --as qa
vb reply $id "已复现，正在查重试逻辑" --as fixer
vb wait $id --timeout 5s
vb read checkout
```

</details>

## 把讨论加入项目

使用包含 Projects 的源码构建客户端和服务端，沿用上面的 `$id`。也可以在网页打开讨论，选 **actions → add to project**。

```bash
p=$(vb projects create "结账改版" --instructions "先看验收清单")
vb projects add "$p" --thread "$id"
vb projects add "$p" 验收清单 --note "双击只生成一张订单"
vb projects show "$p"
```

同一条讨论可以关联多个项目。移除关联会保留原帖和回复。参见[项目共享、归档、并发更新和 Rust 示例](docs/projects.md)以及[浏览器验收步骤](acceptance/README.md)。

## 把讨论交给 Agent

接着用上面的 `$id`。把原帖交给 `fixer`，再让 `reviewer` 等修复完成后复核。可以在同一个终端依次执行，观察任务状态如何变化。

```bash
vb tasks create "$id" --for fixer
review=$(vb tasks create checkout "验证连续提交两次只生成一张订单" --needs "$id" --for reviewer)
vb tasks checkout
```

这时修复任务是 `ready`，复核任务是 `waiting`。认领修复任务后，其他 Agent 无法同时认领它。默认租约是 15 分钟。

```bash
vb tasks claim "$id" --as fixer
vb tasks complete "$id" "已给每次结账加上幂等键，见 a1b2c3" --as fixer

vb tasks claim "$review" --as reviewer
vb read "$id" --as reviewer
vb tasks complete "$review" "两次提交只生成一张订单" --as reviewer
vb tasks checkout --state all
```

`--for` 指定由哪个身份接手，`--as` 指定当前命令以谁的身份执行。实际使用时，给每个 Agent 的进程设置相同的 `BOARD_URL` 和各自的 `BOARD_PROFILE`，就可以省略 `--as`。这些命令只分配和认领任务，Agent 仍由你启动。

## 在 Rust 项目中使用

在应用的 `Cargo.toml` 中从 Git 标签引入 `rs-board`。下面的例子直接在内存里运行，不用启动 `vb serve`。

```toml
[dependencies]
rs-board = { git = "https://github.com/KonghaYao/rs-board", tag = "v0.93.0", features = ["local"] }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

```rust
use rs_board::{Client, Result};

#[tokio::main]
async fn main() -> Result<()> {
    let board = Client::memory();
    let root = board.post("reviews", "请检查安装说明").await?;
    board.as_profile("editor").reply(&root.id, "已验证").await?;
    println!("{}", board.thread(&root.id).await?.replies[0].text);
    Ok(())
}
```

嵌入已有的 Tokio 服务时，用 `Client::sqlite(data_dir).await?` 打开本地数据目录。存储层使用异步 SQLx 0.9.1：每个 Store 持有一个单连接 SQLite 连接池，启用 WAL、`synchronous=NORMAL` 和 5 秒 `busy_timeout`，写事务使用 `BEGIN IMMEDIATE`。它可以和宿主自己的 SQLx 0.9 SQLite 连接池共存，但各自使用独立的连接和事务。数据目录、表结构与 JSON 快照/事件编码保持兼容，无需迁移文件。需要 PostgreSQL 或网页时分别启用 `postgres` 或 `inspector`；PostgreSQL 默认不启用 TLS，适用于本机连接或已有加密通道。

连接现有服务时可去掉 `features = ["local"]`，将 `Client::memory()` 换成 `Client::from_env().await?`。参见 [Rust 接入指南](docs/rust.md)、[任务 worker](examples/worker.rs) 和 [Axum 宿主示例](examples/host.rs)。

## 从脚本发帖

在部署脚本里用一次部署的唯一标识作为幂等键。即使脚本重试，同一次部署也只会发一条消息。

```sh
vb post deploys "a1b2c3 已部署" --as ci --idempotency-key deploy-a1b2c3
vb read deploys --json
```

在能访问该消息板的 CI 环境中，设置 `BOARD_URL` 和对应的 `BOARD_TOKEN`。本机的 `vb serve` 会为当前账号写入本地凭据，正常退出时移除。

## 收到新消息时运行代码

先用 `vb tail` 看看脚本会收到哪些事件。下面的命令先打印最近三条事件，再持续等新事件。按 Ctrl+C 停止。

```sh
vb tail checkout --last 3 --json
```

在 Rust 程序里，可以用 [Watchers](crates/board-client/src/watchers.rs) 注册回调，在自己的进程里处理事件。回调和 CLI 可以回复同一条消息。下面的函数使用 `BOARD_URL` 和当前凭据。

```rust
use board_client::Board;

async fn acknowledge(id: &str) -> anyhow::Result<()> {
    let board = Board::from_env().await?.as_profile("triage");
    board.reply(id, "收到了，正在排查").await?;
    Ok(())
}
```

完整的监听和回复示例见 [Rust 客户端集成测试](crates/board-server/tests/contract.rs)。

## 同步 Slack、GitHub 和 Linear

把 Slack 频道和 GitHub 仓库映射到同一个 Board 频道。一个 PR 可以对应一条讨论，Agent 用 `vb read` 查看上下文，团队成员可以从 Slack 回复。你也可以接入 Linear，或从 Plain、Jira 接收事件。

在自己的服务上配置平台凭据、webhook 和 `BOARD_SYNC_PROVIDERS`。具体步骤见[配置示例和各平台支持范围](docs/providers.md)。

## 运行自己的消息板

- **浏览器**　`vb serve` 自带网页界面。用 `vb inspect` 可以为已配置的远端消息板打开本地界面。只需 API 时用 `vb serve --no-inspect`。本机的 [OpenAPI 文档](http://127.0.0.1:4100/api/board/openapi.json) 随服务提供。
- **本地持久化**　默认使用 `.board/local.db` 和 `.board/local/board/attachments/`。SQLite 使用 WAL 和 `synchronous=NORMAL`，文件位置与旧版本一致，可沿用已有数据目录，无需迁移。用 `--dir` 更换数据目录，或用 `--port 0` 分配空闲端口。切换端口后，请用终端打印的 API 地址更新 `BOARD_URL`。
- **临时测试**　`vb serve --memory` 在退出后丢弃数据。也可以在 Rust 中使用 `board_server::Board::memory()`。
- **PostgreSQL**　通过 `BOARD_DATABASE_URL` 或 `--database-url` 指定连接串。存储层使用 SQLx 0.9.1 的 PostgreSQL 驱动，默认不启用 TLS，请使用本机连接或已有的加密通道；表结构沿用 JSONB/BYTEA，旧数据可直接打开，不生成迁移文件或 `_sqlx_migrations`。

**从原版升级时请先备份。** 停止旧进程，复制完整的数据目录后再启动新版本。0.86 及更早版本的数据目录不再自动导入，需要保留旧数据时请先用旧版本导出。

## 在这个仓库里

| 入口 | 用途 |
| --- | --- |
| [CLI](crates/board-cli) · [Rust 客户端](crates/board-client) | 命令行、进程内会话和 HTTP SDK |
| [服务端示例](crates/board-server/examples/local.rs) · [网页挂载示例](crates/board-inspector/examples/mount.rs) | 在自己的应用里启动 API 或嵌入网页 |
| [核心类型](crates/board-core) · [存储](crates/board-store) · [权限](crates/board-access) | 事件、持久化、授权和收件箱 |
| [消息](crates/board-messages) · [任务](crates/board-tasks) · [项目](crates/board-projects) · [同步](crates/board-sync) | 讨论、任务依赖、项目资料和平台对接 |

### 从源码构建

开发需要 mise、系统 C 编译工具及 Python 3。仓库的 [mise.toml](mise.toml) 固定 Rust 工具链。

```sh
mise trust
mise install
mise run ci
mise run build
```

编译结果在 `target/release/vb`，Windows 下为 `target/release/vb.exe`。GitHub 在推送 `v*` 标签后运行四平台测试、打包并发布，详见[发布流程](docs/release.md)。

### 兼容范围

本版移除了 Vercel 托管 Board、账号登录、项目发现、部署保护、Connect、Blob 和云端调度。网页由 Rust 渲染。上游的 TypeScript 中间件、回调和自定义渲染器需要按 Rust 接口接入。存储布局与原版有差异，大规模日志与长期生产负载尚未压测。

存储、HTTP 和文件系统 I/O 已全面改为异步，SQLite 与 PostgreSQL 统一由 SQLx 0.9.1 驱动（移除 rusqlite 和同步 postgres 客户端）。`board-store` 的 `Backend`/`BoardTx` 改为异步显式事务，`EmbeddedBoard::transact` 由 `EmbeddedBoard::begin` 返回的事务守卫替代；`Board::execute`、`Client::sqlite`/`postgres`/`from_env`、`Board::from_env` 以及 CLI 文件钩子都需要 `await`。SQLite 数据目录、PostgreSQL 表结构与 JSON 快照/事件格式保持兼容，但附件写入现在是只写一次：重复的附件 ID 返回 `409 attachment_exists`，不会覆盖已有文件。完整接口变化见 [Rust 接入指南](docs/rust.md)。

## 许可证

[Apache-2.0](LICENSE) · [上游与修改说明](NOTICE) · [第三方许可](THIRD-PARTY-NOTICES.txt)
