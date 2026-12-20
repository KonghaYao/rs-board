# SQLite 多端同步实验

`sqlite-sync` 是独立的 Rust 包，提供可嵌入的 `Client`、`Server`、独立服务进程 `syncd` 和示例应用 `notes`。默认配置可在一台机器上运行三个原生客户端，每端保有独立 SQLite 文件。没有接入 Board 的业务表、`vb` 命令或现有第三方同步流程。

## 十分钟试用

在仓库根目录执行。下面的两个终端须使用同一工作目录和同一个临时凭证。示例使用新文件，重复试验时另选目录。

```bash
cargo build --locked -p sqlite-sync --bins
mkdir -p target/notes-demo
umask 077
python3 -c 'import secrets; print(secrets.token_urlsafe(32))' > target/notes-demo/token
export SYNC_TOKEN="$(cat target/notes-demo/token)"
target/debug/syncd target/notes-demo/server.db 127.0.0.1:4719
```

另开一个终端。先让三个客户端看到同一条记录，再离线编辑不同列。

```bash
export SYNC_TOKEN="$(cat target/notes-demo/token)"
url=http://127.0.0.1:4719
notes() { target/debug/notes "target/notes-demo/$1.db" "${@:2}"; }
notes A add memo 草案 待复核 gray
for device in A B C; do notes "$device" sync "$url"; done

notes A set memo title 定稿
notes B set memo color blue
notes C set memo body 已复核
notes B status
for device in B C A B C; do notes "$device" sync "$url"; done
for device in A B C; do notes "$device" list; done
```

三端都应显示标题「定稿」、正文「已复核」和颜色 `blue`，游标均为 4。同步按调用执行。宿主可以在联网、回到前台、定时器触发或本机写入后调用。应用读写无需网络。

### 再试一次冲突

```bash
notes A set memo title 发布
notes B set memo title 暂缓
notes A sync "$url"
notes B sync "$url"
notes B list
notes B conflicts
```

A 的修改先提交。B 看到「发布」，`conflicts` 中保留「暂缓」和操作 ID。用户确认合并内容后，可以通过 `notes B set memo title 待确认发布` 创建新操作，再次同步并确认结果，最后用 `notes B dismiss 原操作ID` 删除旧草稿。只允许删除已隔离的草稿。冲突在协议中是成功对账的结果，调用方应查看返回的 `conflicts` 数量。网络错误等未完成的请求会以非零状态退出，可重试同一条 `sync` 命令。

### 导入旧笔记

```bash
notes A import /path/to/old.db
notes A status
notes A sync "$url"
```

按只读方式查询来源库的 `notes(id,title,body,color)`，四列都要求非空文本。每次导入是一笔只插入的本地事务，保留来源 ID。重复键或超限会回滚整批。来源库中缺少的记录不会被解释成删除。目标副本应使用新文件，禁止直接把有业务数据的同名表标成已同步。此例适合小批量初始化，大库分块发布尚未实现。

## 嵌入其他应用

应用和服务端需要相同的可信表声明。服务进程默认使用 `Schema::notes()`，也可通过环境变量 `SYNC_SCHEMA` 指向本地 JSON 文件。两端数据集名默认 `notes`，可用 `SYNC_DATASET` 改名。以下示例把普通条目与只能追加的审计事件放进同一事务。

```json
{
  "tables": {
    "items": {"columns": {"label": "text", "detail": "nullable_text"}, "append_only": false},
    "events": {"columns": {"message": "text"}, "append_only": true}
  }
}
```

```bash
SYNC_SCHEMA=items.json SYNC_DATASET=items target/debug/syncd target/notes-demo/items-server.db 127.0.0.1:4720
```

`notes` 客户端固定使用笔记表。自定义表用 Rust SDK 读写。下面的代码在 Tokio 运行时中调用，依赖 `sqlite-sync`、`serde_json` 和 `anyhow`。

```rust
use sqlite_sync::{Schema, client::Client};

async fn create_item(token: &str) -> anyhow::Result<()> {
    let schema: Schema = serde_json::from_reader(std::fs::File::open("items.json")?)?;
    let mut client = Client::open("items-local.db", schema, "items")?;
    let op = client.write(|tx| {
        tx.execute("INSERT INTO items(id,label,detail) VALUES(?,?,NULL)", ("i1","第一项"))?;
        tx.execute("INSERT INTO events(id,message) VALUES(?,?)", ("e1","已创建 i1"))?;
        Ok(())
    })?;
    let status = client.sync("http://127.0.0.1:4720", token).await?;
    println!("operation {op:?}, status {status:?}");
    Ok(())
}
```

实际应用应生成全局唯一、稳定的行 ID。可用普通 SQLite 只读连接查询共享表。也可调用 `Server::open(path, schema, dataset, token)?.router()`，把路由挂载在已有 Axum 服务中。文件初始化和 SQLite 调用会执行同步 I/O，长同步任务宜由独立工作线程承担。

## 一次写入如何收敛

1. `Client::write` 打开即时事务。受管连接的临时触发器仅在回调期间记录每个主键第一次修改前的值。提交前读取最终值，消去无变化的行和列，将净变化与本机写入放在同一事务。保存点回滚也会撤销捕获记录。使用 SQLite 自带 SQL 和 rusqlite hooks，无需为整个工作区启用 Session 的构建期绑定生成。
2. 每个数据集只允许队首操作在途。发送前持久化发送内容、操作 ID 和已应用位置。服务器在一个事务内校验历史、检查字段版本与原值、应用整批、写入日志与回执。拒绝时回滚该批全部数据并保留拒绝回执。相同副本和操作 ID 重试得到原结果，复用 ID 修改内容会失败。
3. 回执只告诉客户端结果。客户端拉取固定终点前的连续日志，并核对自己的提交。下载在本地写锁外进行，缺页或断网时可安全重试。正常情况下自己的下一条提交已经可见，可以直接核销。存在交错写入时，在一个本地事务内撤销待发效果、应用已确认记录、重放剩余修改、更新游标。
4. 不同字段可以合并。若相同字段被改过再改回，或同一主键的对象被删除后重建，旧编辑仍会发生冲突。删除要求整行没有被修改。冲突操作及其后尚未确认的操作都会保留为草稿，保守处理可能有依赖的修改。应用可以检查和重提。
5. 客户端保存数据集代次和已应用提交的随机标识。新库、旧备份复用相同序号、分页期间历史分叉、表结构在运行中变化都会触发检查。遇到历史不符时保留原库和草稿，确认权威来源后再重建新副本。此检测不能恢复服务端丢失的数据。

### 协议和边界

所有接口位于 `/v1/datasets/{dataset}` 下，使用 Bearer 认证。请求和响应的 Rust 定义见 [protocol.rs](../crates/sqlite-sync/src/protocol.rs)。

| 接口 | 行为 |
| --- | --- |
| `POST /open` | 返回表结构摘要、数据集代次、当前序号和提交标识 |
| `POST /push` | 上传一笔行变化，返回已接受序号或可查阅的冲突原因。重发原请求即可对账 |
| `GET /changes?after=0&through=42&epoch=...` | 返回连续整笔提交以及页首之前和页末的标识。每页最多 32 笔，提交正文总量上限约 1 MiB |

- 一个文件绑定一个数据集和一种角色，服务端每个数据集使用单一写入队列，最多 32 个活动或等待中的数据库任务。收到 503 后退避重试。每个令牌持有者均能读写全部共享数据，副本 ID 用于去重。示例服务仅监听回环，跨机部署需要 TLS 和可信访问控制。
- 表和列名限小写 ASCII 标识符。共享表由 SDK 建立，隐含 `id TEXT PRIMARY KEY NOT NULL`，其余列支持必填和可空文本。只支持稳定键的字段修改、插入、删除和只追加表。应用私表不上传。触发器、附加索引、跨表外键、修改主键和业务命令需要单独适配。
- 回调只供受信任的宿主代码使用。所有共享写都必须经过 SDK，禁止替换连接钩子、直接修改元数据、从其他连接写共享表或复制一个有待发操作的副本当作新设备。SDK 无法推断跨表读取所表达的业务前置条件。
- 每笔至多 1,024 个变更行，变化数组序列化后至多 256 KiB。成本包括字段修改前后的值。较大的正文可能需要先缩小字段再修改或删除，附件应由应用另行管理。
- 当前保留完整日志、回执和删除标记。新设备从零分页追赶。临时下载占用本机存储，重放时需要在内存中处理待发队列。尚无自动快照压缩、日志回收、成员角色、大对象传输和后台常驻同步。

## 复验

```bash
cargo test --locked -p sqlite-sync
cargo build --locked -p sqlite-sync --bins
python3 acceptance/sqlite_notes.py
```

也可运行 `mise run notes-dogfood`。脚本启动真正的服务端、三份独立副本及回环代理，检查丢回执、强杀重启、并发编辑、草稿隔离、过期删除、第二页中断和只读导入。最后直接读取四个 SQLite 文件，期望第 45 笔提交后可见的 37 条笔记完全一致。各端私有元数据应当不同。
