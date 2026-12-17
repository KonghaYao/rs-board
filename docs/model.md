# Rust 数据模型与 0.87 迁移

0.87 改动了直接使用 Rust crate 时的接口。命令行参数和 HTTP 字段名保持原样。0.86 的 SQLite 和 PostgreSQL 数据可以直接读取。升级前可按文末的步骤在临时库验证。

## 读一条任务

任务挂在讨论串根消息的 `task` 字段上。按消息 ID 从 `State.messages` 查到根消息后，就可以匹配任务状态。

```rust
use board_core::{State, TaskState};

fn ready(state: &State, id: &str) -> bool {
    state.messages.get(id)
        .and_then(|message| message.task.as_ref())
        .is_some_and(|task| task.state == TaskState::Ready)
}
```

对回复调用 `message.root_id()` 可得到根消息 ID。`reply_to` 记录对另一条回复的引用。`thread` 标识整个讨论串。消息 ID、讨论串标识和事件游标在协议中都是字符串。

## 直接调用 crate 时的变化

| 数据 | 0.87 Rust 访问方式 | 序列化约定 |
| --- | --- | --- |
| 消息、身份、频道、附件 | `State` 中的四个表分别保存 `Message`、`Actor`、`Channel`、`Attachment` | 表键保持不变。附件的 `media_type` 写为 `type` |
| 发起者 | `request.by.actor`、`request.by.principal` 和 `request.by.profile.as_deref()` | `By` 表示身份，`Actor` 保存展示信息，`ActorKind` 区分人、Agent、工作流、部署和外部用户 |
| 消息属性 | `message.labels.get("phase")`、`message.reactions.get("👀")` | 标签、回应和投递失败记录使用有序映射。回应的值是身份列表 |
| 任务 | `message.task.as_ref()`、`task.state`、`task.assignee` | `TaskState` 写为原有小写值，`assignee` 写为 `for` |
| 事件 | `event.kind`、`event.message.as_ref()`、`event.by.as_ref()` | `kind` 写为 `type`。系统触发的任务事件可以没有操作者 |
| 租约 | `task.claim` 是公开的认领信息，`state.extra.tasks.leases` 存放内部租约 | 对外只展示认领人和截止时间。凭证摘要保留在存储内 |

[模型](../crates/board-core/src/model.rs)、[事件](../crates/board-core/src/event.rs)和[任务](../crates/board-core/src/task.rs)由 `board-core` 定义。扩展事件名和未知身份类型分别由 `EventKind::Other` 和 `ActorKind::Other` 原样保留。内容块、来源信息、平台载荷和各模块自有扩展继续使用 JSON。带有 `rest` 的记录会保留未识别字段。

## 更新与重放

[任务转换](../crates/board-tasks/src/transition.rs)在一次事务里更新任务、租约、标签和消息版本，并追加事件。任务状态变化推进 `message.version`，保留条件编辑使用的 `message.revision`。例如认领后仍可以用认领前的文本修订号编辑未变的文字。

`State.messages` 保存最新内容，`event.message` 保存事件发生时的快照。查看历史认领时应读当时的快照。任务随后完成也不会改写已有事件。SQLite 与 PostgreSQL 继续使用原来的状态、事件和附件表。

## 升级与回退复验

把两版可执行文件的路径分别设为 `OLD` 和 `NEW`。在仓库根目录执行以下命令。第一条命令自行创建临时 SQLite 库。第二条命令需要把 `BOARD_TEST_POSTGRES` 指向独立的临时 PostgreSQL 库。

```sh
python3 acceptance/roundtrip.py "$OLD" "$NEW"
python3 acceptance/roundtrip.py "$OLD" "$NEW" --postgres
```

脚本先用旧版发帖、回复、上传附件和认领任务，再用新版读取、续租、完成并回复，最后用旧版核对更新后的讨论串和任务。此处的旧版指 rs-board 0.86.0。上游 TypeScript A2 数据的导入由 [upgrade.py](../acceptance/upgrade.py) 单独验证。
