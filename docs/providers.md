# 第三方同步

`vb serve` 默认使用本地存储。未配置同步时，本地发帖、回复和读取不会联系第三方。配置后，`board-sync` 直接接收平台发来的 HTTP 请求。读取来源和外发消息时，它使用对应安装的凭据访问平台 API。

## 配置一条同步

下面的示例将 Slack 的 `C012345` 和 GitHub 的 `example/project` 映射到 Board 的 `engineering` 频道。两个安装的本地名称分别是 `chat` 和 `code`。平台消息 ID、作者 ID、投递记录和 webhook 地址都使用该名称。更换安装名称会改变这些记录的查找方式。

先通过自己的密钥管理方式给服务进程注入 `SLACK_SIGNING_SECRET`、`SLACK_BOT_TOKEN`、`GITHUB_WEBHOOK_SECRET` 和 `GITHUB_TOKEN`。再设置配置并启动服务。

```sh
export BOARD_SYNC_PROVIDERS='{
  "chat": {
    "platform": "slack",
    "channels": {"C012345": "engineering"},
    "secretEnv": "SLACK_SIGNING_SECRET",
    "tokenEnv": "SLACK_BOT_TOKEN",
    "botUserId": "U012345",
    "join": false
  },
  "code": {
    "platform": "github",
    "channels": {"example/project": "engineering"},
    "secretEnv": "GITHUB_WEBHOOK_SECRET",
    "tokenEnv": "GITHUB_TOKEN"
  }
}'
vb serve --dir .board --port 4100 --no-open
```

将对应平台的 webhook 投递到部署的 `/webhooks/chat` 或 `/webhooks/code`。本地监听地址默认是 `127.0.0.1:4100`。平台在外网时，需由你自己的 HTTPS 入口转发 webhook，并保留原始请求体与签名头。Board 的客户端 API 位于 `/api/board` 下。

另开终端，用启动服务时输出的 API 地址访问。

```sh
export BOARD_URL=http://127.0.0.1:4100/api/board
vb sources
vb sources chat events C012345 --limit 5
vb sources chat read C012345 --limit 10
vb sources code events example/project --json
```

发到 Slack 的根消息会成为 Board 中的新线程。GitHub 上新建的 PR 会成为带有 `pr`、`state` 等标签的根消息。这个频道同时映射了 Slack，PR 根消息也会投递到 Slack。用 `vb sync <消息 ID>` 查看线程目标和该消息的副本。标明 `noSync` 的消息留在 Board，根消息设置 `noSync` 时回复也留在 Board。

## 安装字段

| 字段 | 含义 |
| --- | --- |
| `platform` | `slack`、`github`、`linear`、`plain` 或 `jira`。省略时使用安装名。 |
| `channels` | 平台频道、仓库、团队或站点到 Board 频道的映射。Slack 支持频道 ID 和 `#name`，推荐使用 ID。 |
| `channel` | 未匹配到具体映射时，接收入站事件的默认 Board 频道。 |
| `secretEnv` | 存放 webhook 签名密钥的环境变量名。 |
| `tokenEnv` | 存放平台 API 令牌的环境变量名。出站、读取来源、解析 Slack 名称和复制文件需要它。 |
| `botUserId` | 本安装的机器人用户 ID，用于忽略本安装自己的事件。 |
| `api` | 可选的 API 地址。Slack 与 GitHub 填 API 根路径，Linear 与 Plain 填 GraphQL 端点。请求会携带平台凭据。 |
| `join` | Slack 允许 `vb sources chat join C012345` 时设置为 `true`，默认关闭。读取不会自动加入频道。 |
| `asBot` | Slack 设置为 `true` 时使用机器人身份，正文带有作者名。 |
| `workspaceId`、`basicAuthEnv` | Plain 可指定工作区 ID，以及存放 webhook Basic Auth 用户名与密码组合的环境变量。 |
| `site` | Jira 站点在 `channels` 中使用的名称，默认与安装名相同。站点名和 Jira 内部 issue ID 共同标识线程，移动项目后仍可追踪。 |

环境变量 `BOARD_SYNC_PROVIDERS` 的值是完整的 JSON 对象。以库方式嵌入时也可以在 `State.extra["providers"]` 中给出同一结构。环境变量优先。嵌入式配置随状态持久化，建议只存变量名。已注册到 `/watchers` 的远端同步也会出现在来源列表中，它的凭据和读取 API 留在运行该安装的一端。

## 支持方向

| 平台 | 入站 | Board 向平台写入 | 按需读取 |
| --- | --- | --- | --- |
| Slack | 消息、编辑、删除、表情、附件 | 新线程、回复、编辑、删除、表情、文件及输入状态 | 公开频道、线程和消息链接。仅限本工作区中应用已加入的公开频道。 |
| GitHub | PR、issue、评论、行内评审、评审结论及工作流运行结果 | 已关联 issue 或 PR 的评论、评审回复、评论修改与删除、支持的表情 | 支持按已同步的 GitHub 链接查询本地记录。没有通用仓库读取命令。 |
| Linear | issue 及评论 | 在映射团队建 issue、发表评论、修改、删除评论和添加表情 | 团队、项目链接、issue 编号或链接 |
| Plain | 工单生命周期、用户消息、客服回复、内部备注及附件 | 只接收 | 工单 ID、引用号或链接 |
| Jira | issue 创建、更新、删除通知，评论创建、编辑和删除，支持文档格式的内容 | 只接收 | 无 |

各平台的签名均针对原始字节计算。Slack 使用 `x-slack-signature` 和 `x-slack-request-timestamp`，GitHub 使用 `x-hub-signature-256`，Linear 使用 `linear-signature`，Plain 使用 `plain-request-signature`，Jira 直连入口使用 `x-hub-signature` 及 `sha256=` 前缀。Jira 的格式转换函数 `board_sync::jira_events` 也可以单独接收已解析的原生 JSON。

示例中的服务令牌应按实际启用的方向授予权限。Board 的来源读取和加入命令沿用全频道 `manage` 权限要求。事件历史、导入和投递记录沿用同步权限及原有的令牌范围规则。

## 兼容范围和验证

- 已移除 Vercel Connect 的投递封装、平台凭证代理、托管同步配置、项目身份及部署唤醒。需要自行安装第三方应用、配置 webhook 和维护令牌。CLI 中查询单条消息的同步位置仍可使用。
- 本实现提供静态频道映射。原先在 TypeScript 中注入的自定义路由函数、渲染器、认证中间件和 Chat SDK 适配器不会自动迁移。已同步平台消息可按平台 ID 及回执定位。
- Slack 文件在正文成功后按独立任务上传，支持同步回执。当前没有复刻原版的全部内联图片布局、复杂消息预览、语音会议格式或多工作区 OAuth 流程。Plain 事件按 webhook 中提供的工单字段处理，缺少的工单字段可能需在来源读取时补查。
- 通过 `cargo test -p board-sync` 运行签名、去重、导入、回执、重放、来源读取、文件与出站投递测试。网络测试使用回环地址上的模拟 API。该结果不包含真实平台账号的在线联调。
