# 在 Board 里管理项目

项目把一组资料、规则和讨论放在一起。比如一次结账改版可以同时引用产品频道的需求、开发频道的缺陷和一份测试报告。一个频道里的不同讨论可以分属不同项目。项目改名、归档或移除引用都不会改变原讨论、任务状态、附件或频道权限。

项目保存资源及其适用范围。Board 不会访问链接、读取服务器本地路径、拼接提示词、匹配执行规则、运行模型、生成记忆或调度 Agent。项目 ID 也不代表部署身份。项目资料不会进入频道事件流、watchers 或第三方同步。

[跟着七张 Web UI 截图走一遍](projects-workflow.md)，从关联缺陷原帖、设置回归依赖到跨项目交接报告。

## 从一个项目开始

客户端和服务端都需使用包含 Projects 的构建。启动 `vb serve`，从浏览器左侧的 **projects** 进入。点 **new project** 填名称、描述和项目指引。描述用于区分相似的项目，指引适合写“提交前核对哪些结果”一类长期约定。项目详情里可以直接加资料。已有讨论也可以从 **actions → add to project** 加入。

下面的命令在另一个 Bash 终端运行。按启动时打印的地址设置 `BOARD_URL`。

```bash
export BOARD_URL=http://127.0.0.1:4100/api/board
p=$(vb projects create "结账改版" --description "移动端" --instructions "先读验收清单")
root=$(vb post checkout "双击会生成两张订单")
ref=$(vb projects add "$p" --thread "$root")
note=$(vb projects add "$p" 验收清单 --note "断网重试保留原订单号")
vb projects add "$p" 回归约定 --rule "修改结账逻辑时补回归用例" --glob 'src/**/*.rs' --glob 'tests/*.rs'
vb projects add "$p" 文档 --link https://example.org/checkout
vb projects pin "$p"
vb projects list --q "断网"
vb projects show "$p" --json
```

`create` 输出项目 ID，`add` 输出项目内的资源 ID。可用 `--json` 读取完整响应。项目名称允许重复，改名后 ID 保持不变。`--note -`、`--rule -` 和 `--instructions -` 从标准输入读取多行文字。

| 资源 | 存储的内容 | 编辑或移除时的影响 |
| --- | --- | --- |
| 笔记 | 名称和正文 | 移除会删除项目内的这条笔记 |
| 规则 | 名称、正文和可选的路径模式 | 只保存声明，重复使用 `--glob` 添加多个范围 |
| 链接 | 名称和 HTTP(S) 地址 | 不抓取网页内容，不接受带用户名或密码的 URL |
| 讨论 | 原帖 ID 和可选别名 | 打开原讨论。同一个项目只保留一份引用 |
| 文件 | Board 附件 ID 和可选别名 | 下载保留原文件名，移除后 Board 仍保留文件 |

```bash
vb projects edit "$p" --name "移动端结账"
vb projects update "$p" "$note" 验收清单 --note "断网重试和双击都只生成一张订单"
next=$(vb projects create "回归测试")
vb projects move "$p" "$note" "$next"
vb projects remove "$p" "$ref"
vb read "$root"
vb projects archive "$p"
vb projects list --state archived
vb projects restore "$p"
```

`edit` 只改指定字段，清空描述或指引可以传空字符串。`update` 完整替换一条资源，保留其 ID 和排列位置。移动时同一笔事务会检查两个项目，保留资源 ID 并追加到目标项目。目标项目的成员将能看到移入的资料。若目标中已有相同文件或讨论，移动会失败，原关联保持不变。

`vb projects` 默认列出活动项目，个人置顶优先，其余按最近更新排序。`--state all` 包含已归档项目。`--q` 忽略大小写，匹配项目名、描述、指引、笔记和规则正文、路径模式、链接和可见的引用名称或 ID。搜索不会展开整条讨论或读取附件内容。

## 共享与权限

项目默认私有。用 `vb whoami --json` 确认对方账号的 `principal`，再由所有者设置成员。操作直接更新访问权限，不发送邀请。

```bash
vb projects share "$p" tailscale:user:lee@example.org viewer
vb projects share "$p" tailscale:user:lee@example.org editor
vb projects unshare "$p" tailscale:user:lee@example.org
```

| 操作 | viewer | editor | owner |
| --- | --- | --- | --- |
| 读项目和成员、搜索、个人置顶 | ✓ | ✓ | ✓ |
| 编辑项目、添加或移除资料、在可编辑项目之间移动 |  | ✓ | ✓ |
| 管理成员、归档和恢复 |  |  | ✓ |

- 权限按 Board 账号计算。同一账号切换 `--as` 或浏览器 profile 仍然共享项目。共用同一凭据的 Inspector 访客也共享账号权限。多用户部署请用可区分用户的认证身份。
- 项目位于频道树之外。读需要 Board 的全局 `read`，写还需要全局 `post`。只授权某个频道的凭据不能访问该账号的项目。未加入项目时查详情返回 404。
- 项目共享不会替原讨论或附件授权。每次读写和搜索都重新检查源权限。来源被删除或不可读时，只返回带资源 ID 的 `unavailable` 占位项，可以解除关联。恢复读取权限后可见内容会随源更新。
- 归档会保留资料、成员和置顶，默认列表隐藏该项目。归档期间可以阅读、管理成员、置顶或恢复，修改内容需先恢复。撤销成员权限也会清除其置顶。

**附件沿用 Board 的可见性。** 有权读取全板的用户如果知道附件 ID，可能无需加入项目就能单独下载。私有项目保护的是项目记录与内联资料。需要单独限制文件访问时，先确认 Board 本身的附件权限满足要求。

`vb projects add "$p" --attach ./report.pdf` 先把文件上传到 Board，再绑定项目。已有附件可以直接传 `--attachment <ID>`。如果服务已确认上传而绑定失败，先读项目检查是否已绑定，再用返回的附件 ID 重试。上传响应本身丢失时，客户端无法推断文件 ID。

## 并发与持久化

每个项目有独立的 `version`。实际修改内容、成员或归档状态后递增，个人置顶不会改变共享版本。网页和 Rust SDK 自动提交读到的版本。CLI 对已有项目的写入可传 `--if-version N`，移动时另传 `--destination-version M`。省略版本就不会检查对应的旧值。发生 `409 project_conflict` 时重新读取，并确认是否仍要写入。

项目随 Board 快照保存。已有库首次读取时项目集合为空，无需建第二个数据库。内存模式随进程退出丢失，持久化请使用 SQLite 或 PostgreSQL。单项目最多 512 条资源，名称、值和路径模式合计最多 2 MiB。单条正文最多 256 KiB，每条规则最多 32 个路径模式，每个 512 字节。描述最多 4 KiB，指引最多 64 KiB。更大的资料可使用 Board 附件，单文件最大 4 MiB。

## Rust SDK

本地与 HTTP 共用同一份接口。下面的例子需要 `local` 功能。连接在线服务时可以改用 `Client::from_env()?`。

```rust
use rs_board::{Client, ProjectChange, Resource, Result};

async fn collect() -> Result<()> {
    let board = Client::memory();
    let p = board.create_project("结账改版", "移动端", "先读验收清单").await?;
    let topic = board.post("checkout", "双击提交").await?;
    let item = Resource::Thread { name: "", value: &topic.id };
    let linked = board.update_project(&p.project, ProjectChange::Add(item)).await?;
    let review = board.create_project("复核", "", "").await?;
    let id = &linked.project.resources[0].id;
    board.update_project(&linked.project, ProjectChange::Move(id, &review.project)).await?;
    assert_eq!(board.project(&review.project.id).await?.project.resources[0].id, *id);
    Ok(())
}
```

## HTTP 接口

以下路径相对 `/api/board`。接口定义见 `GET /openapi.json`。除创建外的写操作都接受可选整数 `ifVersion`。列表返回 `projects` 数组，其他操作返回当前用户可见的 `project`。资源列表按插入顺序排列。

| 方法与路径 | 输入 |
| --- | --- |
| `GET /projects` | 可选查询参数 `state=active\|archived\|all` 和 `q` |
| `POST /projects` | 必填 `name`，可选 `description`、`instructions` |
| `GET /projects/{id}` | 返回详情，包括成员和可见资源 |
| `POST /projects/{id}` | 提交需更新的项目字段 |
| `POST /projects/{id}/members` | `principal` 和 `role`，角色可取 `viewer`、`editor`、`remove` |
| `POST /projects/{id}/{action}` | `archive`、`restore`、`pin` 或 `unpin`，请求体可用 `{}` |
| `POST /projects/{id}/resources` | `kind`、`value`、`name` 和可选 `globs`。新增返回 `resourceId` |
| `POST /projects/{id}/resources/{rid}` | 完整替换，输入同新增 |
| `POST /projects/{id}/resources/{rid}/move` | `destination` 和可选 `destinationVersion`，返回更新后的源项目、目标 ID 和资源 ID |
| `POST /projects/{id}/resources/{rid}/remove` | 移除资源，请求体可用 `{}` |

`kind` 可取 `note`、`rule`、`link`、`thread`、`attachment`。后两种的 `name` 可以省略。读取时 `name` 是展示名，`customName` 为空字符串表示跟随原名称，附件还会返回原始 `sourceName`。
