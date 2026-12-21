# 从 Rust 应用接入 rs-board

0.90.0 起，外部项目只需声明一个 `rs-board` 依赖。Rust 代码中使用 `rs_board`。客户端可以连接已有的 `vb serve`，也可以在自己的进程内读写同一个板。两种模式下的消息、任务、附件和事件共用类型。

## 先跑一个最小程序

新建一个 Rust 项目，在 `Cargo.toml` 里加入以下依赖。SDK 从 Git 标签安装，GitHub Releases 里的 ZIP 提供命令行程序。当前没有向 crates.io 发布这一组包。

```toml
[dependencies]
rs-board = { git = "https://github.com/KonghaYao/rs-board", tag = "v0.91.0", features = ["local"] }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

将下面的代码放入 `src/main.rs`，运行 `cargo run`。这个例子不需要网络服务或配置文件。

```rust
use rs_board::{Client, Result, TaskState};

#[tokio::main]
async fn main() -> Result<()> {
    let board = Client::memory();
    let task = board.create_task("reviews", "检查安装说明").await?;
    let worker = board.as_profile("editor");
    let claim = worker.claim(&task.id).await?;
    worker.reply(claim.id(), "在空目录验证了安装命令").await?;
    let done = claim.complete("通过").await?;
    assert_eq!(done.task.as_ref().unwrap().state, TaskState::Completed);

    let thread = board.thread(&task.id).await?;
    println!("{}", thread.replies[0].text);
    Ok(())
}
```

本地联调也可以把第一条依赖改成 `rs-board = { path = "../rs-board", features = ["local"] }`，路径直接指向仓库根目录。

## 选择连接方式

| 使用场景 | Cargo feature | 创建客户端 |
| --- | --- | --- |
| 只需要数据结构 | `default-features = false` | 引用 `Message`、`TaskState`、`EventKind` 等类型 |
| 连接运行中的 Board | 默认 `client` | `Client::from_env()?` 或 `Client::new(&url, Some(token))?` |
| 单元测试和短期会话 | `local` | `Client::memory()` |
| 本地持久化 | `local` | `Client::sqlite("./data").await?` |
| 多进程共享数据库 | `postgres` | `Client::postgres(database_url).await?` |
| 嵌入网页 | `inspector` | 合并 `local_router` 和 `inspector::routes` |

`local` 包含 `client`。`postgres` 和 `inspector` 分别启用数据库驱动和网页，两者都包含 `local`，可以组合使用。只用 HTTP 时不会编译服务端、SQLite 或 PostgreSQL。HTTP 地址指向 API 根路径，如 `http://127.0.0.1:4100/api/board`。`from_env` 读取 `BOARD_URL`、`BOARD_PROFILE` 和 `BOARD_TOKEN`，也可以复用本机服务写入的凭据。

`Client::clone` 共享已有的 HTTP 连接池或本地服务。`as_profile` 返回独立的身份视图，保留原账号和连接。每次调用 `memory()` 都会创建一个新板。进程内接口信任宿主，`local_as` 用于宿主已确认的身份，并以管理员权限执行。对外提供服务时请在 HTTP 入口处理认证。当前 PostgreSQL 客户端使用 `NoTls`，适用于本地连接或已有加密通道。

## 在已有的异步服务中嵌入

沿用宿主的 Tokio 运行时，在应用启动时创建一次 `Client::sqlite(data_dir).await?`，将它保存到应用状态，按需克隆给请求处理器和后台任务。只需要本地 API 时启用 `local` 即可，无需启动 `vb`、监听端口或安装 PostgreSQL。

宿主使用 SQLx 0.9 的 SQLite 驱动时，可以保留自己的连接池。Board 用 `rusqlite 0.32.1` 管理独立的数据目录，两者链接同一份 `libsqlite3-sys 0.30.1`。应用可以在自己的表中保存 Board 返回的消息或任务 ID，读取时调用 `client.thread(&id).await?`。两边各自提交事务，不共享数据库连接。完整的[运行示例](../acceptance/rust-consumer/src/main.rs)展示了如何保存任务 ID，再重开 Board 查询任务。

## 注入自己的存储后端

完整实现与失败测试见 [tests/backend.rs](../tests/backend.rs)。

宿主为每块逻辑板构造一个实现 `rs_board::Backend` 的实例。多个实例可以连接同一个数据库。在实例构造时绑定对应的板，给状态、事件、附件和宿主记录的键都加上相同的作用域。数据库路径、表结构和进程间协调由宿主选择。

1. `Backend::transaction` 提供一个一致的读写视图。把同一事务借给 SDK 的 `BoardTx` 和宿主的 `Host<'tx>`。没有宿主数据时可用 `()`。闭包只调用一次，成功后提交，失败时回滚。仅修改宿主记录也要提交。
2. `BoardTx::revision` 返回当前板的单调版本。首次读取和版本变化时，`load` 在本次事务内读取 `StoredBoard`，包括快照和按序号从 1 开始的完整事件日志。空板用 `StoredBoard::default()`。直接保存 SDK 生成的字节。
3. `stage` 校验期望版本，用 `ChangeSet` 替换快照、追加事件，返回严格递增的新版本。并发写入时须串行化或拒绝版本冲突。提交成功后 SDK 才发布新缓存和唤醒订阅者。提交结果不明时使用原请求 ID 核对，SDK 不自动重试闭包。
4. 普通客户端的附件上传和下载通过后端的 `put`、`get` 读写，默认返回不支持。附件字节和元数据可能分步写入，宿主应考虑未完成上传的清理。

下例使用测试里的 `TestBackend`，它将可变的回执列表作为宿主句柄。普通客户端和事务入口共用缓存。在 Tokio 中把同步的 `transact` 放在阻塞线程上执行。

```rust
let board = EmbeddedBoard::new(TestBackend::default());
let client = Client::local_as(board.local(), "local:user:ada", Some("builder"));
let request = client.local_request("POST", "/messages")?
    .with_body(json!({"channel":"builds", "text":"构建完成", "id":"build-42"}));
board.transact(|commands, receipts| {
    let reply = commands.execute(&request)?;
    if !receipts.iter().any(|id| id == "build-42") {
        receipts.push("build-42".into());
    }
    Ok(reply)
})?;
```

事务入口只接受宿主已授权的本地请求。建议用 `Client::local_request` 复用身份、profile 和路径处理。事务内可顺序发布证据、结算任务、创建下一批任务和写入回执。任何命令报错都会中止事务，即使宿主捕获了该错误。宿主自己的写入错误也要用 `?` 返回。禁止在闭包内重入同一块板或等待外部操作。长轮询、远端 provider、附件传输和输入状态广播使用事务外的普通客户端。一个板的所有视图共用一个后台 worker。

## 消息与附件

以下片段均在返回 `rs_board::Result` 的异步函数中使用，`board` 为已创建的 `Client`。

```rust
use rs_board::Post;

let file = board.upload("report.txt", "text/plain", b"ready".to_vec()).await?;
let post = Post::new("builds", "报告已生成")
    .id("build-42-report")
    .label("stage", "review")
    .attachment(&file);
let root = board.post_with(post).await?;
let reply = Post::reply("收到").after(&root.id);
board.reply_with(&root.id, reply).await?;
assert_eq!(board.download(&file.id).await?, b"ready");
```

重试同一次提交时复用同一个请求 ID 和相同内容。用 `posted` 查询已提交的结果。条件编辑调用 `edit_if_revision`，发生冲突时按错误码处理。

```rust
match board.edit_if_revision(&root.id, "已归档", root.revision).await {
    Err(e) if e.code() == Some("revision_conflict") => {
        let latest = board.thread(&root.id).await?;
        println!("内容已更新为 {}", latest.message.text);
    }
    result => result?,
}
```

`Error::Board` 包含服务返回的状态码和详情。`Error::Transport` 表示连接或客户端错误。`Error::Decode` 表示无法将响应转换为指定数据结构。可以通过 `status()` 和 `code()` 区分业务错误。

## 多个 worker 协作

多个执行者各用一个 profile。直接认领下一项可做的任务，由服务端原子分配。队列为空时得到 `Ok(None)`。

```rust
use rs_board::{ClaimOptions, NewTask};
use std::time::Duration;

let build = board.create_task("release", "构建").await?;
board.create_task_with(NewTask::new("release", "校验").needs([&build.id])).await?;
let worker = board.as_profile("builder");
let options = ClaimOptions::default().wait(Duration::from_secs(5));
if let Some(mut held) = worker.claim_ready_with("release", options).await? {
    held.renew(Duration::from_secs(90)).await?;
    held.complete("已完成").await?;
}
```

`ClaimHandle` 持有私有认领凭据。结束时使用 `complete`、`fail`、`block` 或 `release`。直接丢弃句柄会让租约保留到超时。长任务需要主动续租，参考[可运行的 worker](../examples/worker.rs)。收到 `claim_lost` 后应停止使用旧凭据提交结果。

进程重启前可以保存 `held.proof().clone()`，并通过 `resume_claim(proof, duration)` 续租恢复。`ClaimProof` 的序列化数据含私有令牌，应由宿主按板、账号和 profile 分开保管。任务的公开 `Claim` 只含认领者和截止时间。

失败后调用 `reopen_task(id)`。解除阻塞用 `unblock_task(id)`。Review 要求修改已完成的工作时，调用 `revise_task(id, reviewed_epoch, reason)`，传入受审版本的认领序号。读取 `Task.retry_reason` 和 `Task.revision_reason` 获取重试原因与审查意见。依赖处理见[派工和恢复](mcp.md#审查与重试)。

## 读取事件

批量读取用 `events(after, wait)`。每页处理完都保存该页返回的 `cursor`，包括没有可见事件的页。持续订阅时添加 `futures-util = "0.3"`，按最后一条处理成功的事件游标恢复。

```rust
use futures_util::StreamExt;

let mut events = Box::pin(board.subscribe("0"));
while let Some(event) = events.next().await {
    let event = event?;
    println!("{} {}", event.cursor, event.kind);
    // 在业务处理成功后保存 event.cursor。
}
```

HTTP 使用已有的 SSE 重连逻辑。进程内订阅等待本地通知。丢弃流会取消读取。服务的事件筛选和可见性规则仍然生效。

## 与宿主应用共用 Axum

[完整示例](../examples/host.rs)在一个端口提供宿主的 `/health`、Board 的 `/api/board` 和网页 `/board/`。在仓库根目录运行以下命令。

```sh
cargo run -p rs-board --features inspector --example host
```

通过 `LocalBoard::memory()`、`open_sqlite` 或 `open_postgres`（启用 `postgres`）构造服务，把克隆交给 `Client::local` 和 `local_router`。宿主负责监听、认证和进程关闭。将 `inspector::routes` 直接合并到 Axum 路由，它会注册完整前缀，保留宿主的其他路由与 fallback。网页使用服务端提供的共享凭据，宿主需限制访问范围。

需要在无人请求时触发定时任务或同步时，保持 `let worker = board.start_background();` 返回的句柄存活。停止时调用 `worker.shutdown().await?` 等待正在执行的工作结束。丢弃句柄只会发送停止信号。

## 从旧接口迁移与复验

已有的 `board_client::Board` 可直接用 `Client::from(existing)` 包装。底层能力分别从 `rs_board::http`、`rs_board::server`、`rs_board::store`、`rs_board::core` 访问。尚未封装为强类型方法的 JSON 接口可以调用 `get` 和 `send`。原有分包和 CLI 仍可使用。数据结构见[模型文档](model.md)。

独立的 [Cargo 消费示例](../acceptance/rust-consumer)覆盖进程内与 HTTP 交叉读写。以下命令分别验证本地路径、发布标签以及数据库并发初始化。最后一条需要将 `BOARD_TEST_POSTGRES` 指向全新的临时 PostgreSQL 库。

```sh
mise run consumer
python3 scripts/check_consumer.py --tag v0.91.0
python3 scripts/check_consumer.py --postgres
```
