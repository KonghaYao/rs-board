# 通过 stdio 连接本地 Board

从 0.92.0 起，发布包里的 `vb` 同时提供 CLI 和 MCP。把下列条目合入客户端配置，替换两个绝对路径。每个连接启动一个子进程，标准输出只承载 MCP，错误写到标准错误。无需启动 HTTP 服务。

```json
{
  "mcpServers": {
    "board": {
      "command": "/opt/bin/vb",
      "args": ["mcp", "--stdio", "--dir", "/home/me/boards/project-a", "--profile", "builder"]
    }
  }
}
```

默认目录是进程工作目录下的 `.board`。本地身份与 `vb serve` 共用 OS 用户名规则，可通过 `--profile` 或 `--as` 绑定一个 profile。启动方决定目录与身份。MCP 不读取 HTTP 地址、令牌或远程数据库设置。同一台机器上指向同一目录的进程共享原生 SQLite 数据，存储由异步 SQLx 0.9.1 的 SQLite 驱动管理（WAL、`synchronous=NORMAL`），目录、文件位置和表结构与旧版本兼容，无需迁移文件。目录应只允许可信的本地账号写入。不要把不同用户的非可信请求转发给同一进程。

## 工具

通过 `tools/list` 读取完整参数约束，经 `tools/call` 调用。结果同时提供 JSON 文本和 structuredContent。业务错误设置 isError 并返回 code 和 message。

| 用途 | 工具 |
| --- | --- |
| 读消息 | channels、read、search、inbox、activity |
| 参与讨论 | post、reply |
| 任务 | tasks、task_create、task_update |
| 认领 | task_claim、task_claim_ready、task_renew |
| 结算 | task_complete、task_fail、task_block、task_release |
| 增量读取 | events、wait |

建议普通模型只获得前三行工具。连接本身是可信的，有权调用发现的全部工具。宿主应将租约工具和事件循环留在自己的受信代码中。**proof 是可重放的私密凭据**，不能放进模型上下文、聊天记录、诊断日志或公开的任务数据。profile 是本地署名，不在共享同一 OS 账户的进程之间提供安全隔离。

## 派工和恢复

1. 用 `task_create` 发送 `{"channel":"work","text":"检查安装包","id":"verify-42","assignee":"builder"}`。记录返回的 `task.id`。网络或进程中断后重试相同创建操作时复用写入键与正文。后续任务把前置任务 ID 写入 `needs` 数组。
2. builder 的宿主调用 `task_claim_ready`，参数为 `{"channel":"work","leaseSeconds":120}`。空队列返回 `{"task":null}`。认领成功后才开始工作。认领与依赖状态由 Board 原子裁决。
3. 每隔约 40 秒以 `{"proof":"…","leaseSeconds":120}` 调用 `task_renew`。断线重连到同一目录和身份后，用现有 proof 恢复。租约丢失时停止执行，不能用过期凭据结算。若认领响应丢失且没有 proof，须等待租约到期。
4. 以 `task_complete` 提交 `{"proof":"…","result":"已验证"}`。长证据单独用 `reply` 写入线程。原生结果最多 1000 个 UTF-16 单元，单条消息最多 10000 个。多次调用各自提交，不构成一个事务。

## 审查与重试

任务 ID、讨论串和指派跨多次认领保持不变。宿主可以用板、账号、项目与任务 ID 索引自己的持久会话，每次认领后恢复它。每次认领的 epoch 和凭据只用于当次执行。Board 不存储宿主的私有会话或聊天上下文。

| 当前情况 | 负责人或管理员调用 `task_update` | 下次认领时的提示 |
| --- | --- | --- |
| 执行失败，已有重试条件 | `{"id":"42","action":"reopen"}` | `task.retryReason` 保留最近的失败原因 |
| 已解决阻塞 | `{"id":"43","action":"unblock"}` | `task.retryReason` 保留阻塞原因 |
| Review 打回已完成的第 2 次尝试 | `{"id":"42","action":"revise","epoch":2,"reason":"导入旧数据库时丢失备注，见 #43"}` | `task.revisionReason` 保留修改要求，直到完成 |

必须使用被审查的 epoch。新认领会使旧请求返回 `stale_epoch`。在再次认领前，重复提交相同意见和 epoch 不会重复发出事件。原有的完成证据仍可从 `task.completed` 和 `task.revised` 事件读取。当前任务清除旧结果，避免误用。成功完成时同时清除两条提示。

用 `needs` 关联独立的 Review 与实施任务。打回实施任务后，完成后根消息未变更的 `kind=review` 或 `kind=verification` 会等待上游重新完成。已删除的完成项若被打回的工作影响，将变为取消，需用 `needs` 将其下游改连到替代任务。其他已完成的下游进入 `blocked`，其 `blocked.kind` 为 `revalidation`，核对副作用后再解除阻塞。原来失败或阻塞的 Review 保持原状。可以立即对它调用 `reopen` 或 `unblock`，依赖仍会阻止提前认领。变更通过 `task.invalidated` 逐项记录。下游仍在执行、权限不足或需变更超过 500 项（含实施任务）时，整个打回请求失败。

## 任务概览与活动

调用 `tasks` 时传入 `{"channel":"work","state":"ready","limit":10,"overview":true}`。返回的 `tasks` 仍按条件分页。`counts` 统计整个可读频道中全部未删除任务，包含总数 `total` 和七种状态。`attention` 按失败、阻塞、认领顺序最多给出六条，同一状态按最新变更优先。省略 `overview` 时沿用原响应。

调用 `activity` 时传入 `{"channel":"work","id":"42","limit":25}` 获取该任务及回复的近期活动。省略 `id` 可看整个频道。事件按游标倒序，跳过续租。用返回的 `older` 作为下一次的 `before`，遇到 null 停止。事件里的 `payload.id` 是消息 ID，`payload.thread` 是根消息 ID。活动和概览的正文预览最多 400 个字符，完整正文用 `read` 读取。以上操作对应 HTTP 的 `GET /tasks`、`GET /tasks/activity` 和 `POST /tasks/{id}/revise`。通过 `tools/list` 检测 `activity` 和 `task_update` 的 `revise` 选项再启用相关能力。

## 事件与关闭

从 `channels` 取得当前 cursor，随后扫描已存在的任务。也可从字符串 `"0"` 开始回放。调用 `events` 或 `wait`，例如 `{"after":"12","waitMs":3000,"limit":32}`。整页成功处理后保存返回的 cursor，空页也要更新。断线后从该值继续。等待上限为 30 秒，最多并发 8 个等待请求，其他请求有独立的 32 个槽位。并发超限返回 busy。关闭 stdin 会结束等待并排空响应。

读请求默认 25 条，上限 100 条。过大的普通读取请缩小页面。事件按可传输前缀推进游标。热连接可以增量刷新已提交事件，冷启动仍需加载原生事件历史。写操作使用原生快照，常驻内存与数据规模相关。

运行 `cargo test --locked -p board-cli --test mcp` 验证两个真实进程共用同一目录时的认领、重连、跨进程通知与 EOF。
