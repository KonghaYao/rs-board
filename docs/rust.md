# 从 Rust 应用接入 rs-board

0.90.0 起，外部项目只需声明一个 `rs-board` 依赖。Rust 代码中使用 `rs_board`。客户端可以连接已有的 `vb serve`，也可以在自己的进程内读写同一个板。两种模式下的消息、任务、附件和事件共用类型。

## 先跑一个最小程序

新建一个 Rust 项目，在 `Cargo.toml` 里加入以下依赖。SDK 从 Git 标签安装，GitHub Releases 里的 ZIP 提供命令行程序。当前没有向 crates.io 发布这一组包。

```toml
[dependencies]
rs-board = { git = "https://github.com/KonghaYao/rs-board", tag = "v0.93.0", features = ["local"] }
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
| 连接运行中的 Board | 默认 `client` | `Client::from_env().await?` 或 `Client::new(&url, Some(token))?` |
| 单元测试和短期会话 | `local` | `Client::memory()` |
| 本地持久化 | `local` | `Client::sqlite("./data").await?` |
| 多进程共享数据库 | `postgres` | `Client::postgres(database_url).await?` |
| 嵌入网页 | `inspector` | 合并 `local_router` 和 `inspector::routes` |

`local` 包含 `client`。`postgres` 和 `inspector` 分别启用数据库驱动和网页，两者都包含 `local`，可以组合使用。只用 HTTP 时不会编译服务端、SQLite 或 PostgreSQL。HTTP 地址指向 API 根路径，如 `http://127.0.0.1:4100/api/board`。`from_env` 读取 `BOARD_URL`、`BOARD_PROFILE` 和 `BOARD_TOKEN`，也可以复用本机服务写入的凭据。

`Client::clone` 共享已有的 HTTP 连接池或本地服务。`as_profile` 返回独立的身份视图，保留原账号和连接。每次调用 `memory()` 都会创建一个新板。进程内接口信任宿主，`local_as` 用于宿主已确认的身份，并以管理员权限执行。对外提供服务时请在 HTTP 入口处理认证。PostgreSQL 驱动默认不启用 TLS，适用于本地连接或已有加密通道。

## 在已有的异步服务中嵌入

沿用宿主的 Tokio 运行时，在应用启动时创建一次 `Client::sqlite(data_dir).await?`，将它保存到应用状态，按需克隆给请求处理器和后台任务。只需要本地 API 时启用 `local` 即可，无需启动 `vb`、监听端口或安装 PostgreSQL。

本地存储使用 SQLx 0.9.1。workspace 关闭了 SQLx 的默认 feature，只启用 `runtime-tokio`、`sqlite` 和 `json`：不使用 `query!`/`query_as!` 宏，因此不需要 `DATABASE_URL` 就能编译；也没有 TLS feature。每个 Store 持有一个 `max_connections(1)` 的 SQLite 连接池，数据库固定为 `dir/local.db`，附件目录固定为 `dir/local/board/attachments`。连接启用 `journal_mode=WAL`、`synchronous=NORMAL` 和 `busy_timeout=5000`，写事务使用 `BEGIN IMMEDIATE`，只在初始化或尚未执行事务闭包时对 `SQLITE_BUSY`/`SQLITE_LOCKED`（错误码 5/6）做有界退避重试（5 至 320 毫秒，最多 7 次），绝不重跑事务闭包。文件位置、表结构与 JSON 快照/事件编码保持不变，旧数据目录可直接打开；不使用 sqlx migrate，也不会创建 `_sqlx_migrations` 表。

宿主使用 SQLx 0.9 的 SQLite 驱动时，可以保留自己的连接池。Board 使用独立的单连接 SQLx 连接池，两边链接同一份 bundled SQLite，但各自提交事务，不共享数据库连接。应用可以在自己的表中保存 Board 返回的消息或任务 ID，读取时调用 `client.thread(&id).await?`。

## PostgreSQL

通过 `postgres` feature 启用（根 `rs-board` 的 `postgres` 会同时启用 `board-server/postgres` 与 `board-store/postgres`），使用 `Client::postgres(database_url).await?` 或 `Board::open_postgres(url).await?` 连接。连接池为 `PgPool`，默认最多 4 个连接，获取连接超时 10 秒；schema 初始化在一个事务内先执行 `pg_advisory_xact_lock(hashtext('rs-board:setup'), hashtext(current_schema()))`，再运行原有的 `CREATE TABLE IF NOT EXISTS` DDL，advisory 锁随事务释放。表结构、列名与语义不变：`board_state.body` 与 `board_events.body` 继续使用 JSONB，由 `serde_json::Value` 绑定和读取；`board_files.body` 继续使用 BYTEA。JSONB 重新编码后不保证与旧数据字节完全相同，但数据语义兼容。这里同样不引入 sqlx 迁移文件或 baseline。

状态写入在事务内通过 `SELECT revision FROM board_state WHERE id=1 FOR UPDATE` 取得行锁，再用带 revision 条件的更新做 CAS；附件读写走连接池独立查询，不加入 board 事务，也不持有 Store 状态锁。SQLx 的 PostgreSQL 驱动没有启用 TLS feature，默认不提供客户端加密；连接串若要求 TLS 会直接返回连接错误。需要加密时请使用本机连接或已有的加密通道。

## 注入自己的存储后端

完整实现与失败测试见 [tests/backend.rs](../tests/backend.rs)。

宿主为每块逻辑板构造一个实现 `rs_board::Backend` 的实例。多个实例可以连接同一个数据库。在实例构造时绑定对应的板，给状态、事件、附件和宿主记录的键都加上相同的作用域。数据库路径、表结构和进程间协调由宿主选择。

1. `Backend` 要求 `Send + Sync + 'static`。`begin(&self)` 是异步方法，返回一个拥有数据库事务的 `Tx: BoardTx`，不借用 `Backend`；`put`/`get` 也是 `&self` 异步方法，与事务写入可以并发。`BoardTx::host()` 暴露与 `stage`/`commit` 共用同一事务的驱动句柄（GAT `Host<'a>: Send`），宿主可以在同一事务里 `await` 自己的 SQL；不要从该句柄执行 `COMMIT`，也不要直接修改 `board_state`/`board_events`。公开 trait 使用 RPITIT/GAT，不做成 `dyn` 对象。
2. `BoardTx::revision` 返回当前板的单调版本。首次读取和版本变化时，`load` 在本次事务内读取 `StoredBoard`，包括快照和按序号从 1 开始的完整事件日志。空板用 `StoredBoard::default()`。直接保存 SDK 生成的字节。
3. `stage` 校验期望版本，用 `ChangeSet` 替换快照、追加事件，返回严格递增的新版本；它只写当前事务，不提交。并发写入时须串行化或拒绝版本冲突。`commit` 消费事务并在持久化完成后返回；未提交就 `Drop` 的事务必须回滚（Drop 中不能阻塞）。错误路径可以显式调用 `rollback(self).await`，默认实现直接 drop。提交成功后 SDK 才发布新缓存和唤醒订阅者。提交结果不明时使用原请求 ID 核对，SDK 不自动重试闭包。
4. 普通客户端的附件上传和下载通过后端的 `put`、`get` 读写，默认返回 `501 attachments_unsupported`。键必须是单个路径段形式的附件 ID；缺失返回 404 `attachment_not_found`。存储是只写一次语义：已存在的键必须返回重复错误（内置后端为 409 `attachment_exists`），不得覆盖。附件字节和元数据可能分步写入，宿主应考虑未完成上传的清理。

### 异步事务守卫

`EmbeddedBoard::begin().await?` 返回 `BoardTransaction` 守卫。守卫在 `begin` 到 `commit`/`rollback`/drop 期间持有该板的状态锁和一条后端事务；`host()` 暴露同一事务的驱动句柄，`commands` 在候选状态上同步执行 `Commands::execute`，`commit().await?` 先提交后端事务，成功后才发布缓存并通知订阅者。同步闭包只做纯状态运算，不要在其中 `await`、访问网络或读写文件。

```rust
let board = EmbeddedBoard::new(TestBackend::default());
let client = Client::local_as(board.local(), "local:user:ada", Some("builder"));
let request = client.local_request("POST", "/messages")?
    .with_body(json!({"channel":"builds", "text":"构建完成", "id":"build-42"}));
let mut tx = board.begin().await?;
tx.host().push("build-42".into());
tx.commands(|commands| {
    let reply = commands.execute(&request)?;
    Ok(reply)
})?;
tx.commit().await?;
```

上面使用的 `TestBackend` 来自测试，它把可变的回执列表作为宿主句柄；真实的 SQLx 自定义后端中，`tx.host()` 返回同一事务的连接句柄，宿主可以用它 `await` 自己的 SQL。宿主自己的写入错误要用 `?` 返回，失败时调用 `tx.rollback().await` 丢弃事务；直接丢弃未提交的守卫也会回滚事务，缓存保持不变。命令返回错误会把守卫标为 poisoned，panic 会回滚并重新抛出原始 payload，即使外层捕获了 panic 或错误，守卫也不能再提交。取消包含守卫的 future 同样通过 Drop 回滚。

守卫只接受宿主已授权的本地请求。建议用 `Client::local_request` 复用身份、profile 和路径处理。事务内可顺序发布证据、结算任务、创建下一批任务和写入宿主记录。禁止在持有守卫时等待外部操作：不要 `await` HTTP、provider、附件字节读写或其他外部 I/O，也不要调用同一块板的 `local()` 请求（会等待自己持有的锁而重入死锁）。长轮询、远端 provider、附件传输和输入状态广播使用事务外的普通客户端；一个板的所有视图共用一个后台 worker。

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

## 从旧接口迁移

已有的 `board_client::Board` 可直接用 `Client::from(existing)` 包装。底层能力分别从 `rs_board::http`、`rs_board::server`、`rs_board::store`、`rs_board::core` 访问。尚未封装为强类型方法的 JSON 接口可以调用 `get` 和 `send`。原有分包和 CLI 仍可使用。

本版（async + SQLx 0.9.1）的接口与行为变化：

- `Client::sqlite`、`Client::postgres`、`Client::from_env`，`Board::from_env`、`Board::execute`、`Board::request`、`Identity::save`、`Worker::shutdown` 全部改为 `async`，调用处需要 `.await`；`Client::memory`、`Client::new`、`Client::local`、`Board::memory`、`Board::new` 保持同步。
- `board-store` 的 `Backend::begin()` 和 `BoardTx` 的 `revision`/`load`/`stage`/`commit`/`rollback` 都是异步方法，不再使用 `async_trait` 或 `Backend::transaction`。
- `EmbeddedBoard::transact` 由 `EmbeddedBoard::begin().await?` 返回的 `BoardTransaction` 守卫替代，通过 `host()`、`commands()`、`commit().await` 和 `rollback().await` 使用。
- `board-cli` 的 `ClaimStore`、`ReadFile`、`WriteFile`、`VbOptions` 钩子和 `Invocation` 的文件/保存操作改为异步，`Session::vb` 的签名不变。
- 附件存储统一为只写一次：重复 ID 返回 `409 attachment_exists`，缺失返回 `404 attachment_not_found`；非法 ID 返回 `400 invalid_attachment_id`。旧版的覆盖写入不再保留。
- SQLite 数据目录、PostgreSQL 表结构与 JSON 快照/事件编码保持兼容，可以直接打开旧库；本版不提供迁移文件，也不会创建 `_sqlx_migrations`。PostgreSQL 驱动不启用 TLS feature，需要加密通道时请使用本机连接或在外部提供 TLS。
