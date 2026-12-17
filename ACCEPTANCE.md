# rs-board 0.90.0 验收

本轮验证 [Rust SDK](docs/rust.md)、宿主集成和已有协议。测试环境为 Linux AMD64。完整测试列表和交叉验收的退出码见[逐组记录](acceptance/results/v0.90.0.json)。

| 检查 | 结果 |
| --- | --- |
| `mise run ci` | 全特性 221 项通过，关闭服务端默认特性后另跑 3 项嵌入测试。合计 222 个不同测试，含上一版全部 188 项。0 失败、0 忽略。格式、Clippy、功能组合构建与文档示例通过 |
| 独立 Cargo 应用 | `mise run consumer` 通过。独立工作区从仓库根依赖 SDK，通过进程内调用和 HTTP 交叉核对回复、身份、附件、任务、事件、错误码和 Inspector |
| SQLx 宿主 | 在 Rust 1.95、Tokio 1.53.1、SQLx 0.9.0 下，同一进程中使用宿主 SQLite 连接池和 Board 数据目录，认领并完成任务后继续查询连接池。两者共用一份 `libsqlite3-sys 0.30.1` |
| 宿主与 worker | Axum 同一端口可访问宿主路由和网页，终止信号后正常关闭。Rust worker 完成 CLI 创建的任务并回写字数 |
| 真实 PostgreSQL 17.12 | 两个客户端并发创建表、读写与重连、恢复旧租约通过。修复前在 5 个新库均能复现初始化竞争，修复后 5 个新库均通过 |
| 跨版本存储 | 0.87.0 写入、0.90.0 读写、0.87.0 回读，SQLite 和 PostgreSQL 均通过 |
| 上游对照 | 四组客户端与服务端各 13 个场景、Inspector 22 项、浏览器 12 项、旧数据升级 19 项、SQLite 和 PostgreSQL 各 12 项持久化检查通过，PostgreSQL 还通过了协议套件。五组协议检查各 131 项通过、6 项条件跳过 |
| 上游 CLI 实际调用 Rust | 0.87.0 与 0.90.0 均为 153 通过、6 失败，逐项结果无变化。[六项差异](acceptance/README.md#cli-的六条未通过项)涉及 Vercel 相关行为和 React 资源比对 |

用 `python3 scripts/check_consumer.py --postgres` 复验数据库并发初始化，需将 `BOARD_TEST_POSTGRES` 指向全新的临时库。用 `python3 scripts/check_consumer.py --tag v0.90.0` 验证 Git 依赖。

## 历史记录 · rs-board 0.87.0 验收

本轮验证 [Rust 类型迁移](docs/model.md)。上游对照为 [Board 5563ddc](https://github.com/vercel/board/tree/5563ddc49268c58dbf550dcdd6ab8f14f083ab32)，旧版对照为 [rs-board v0.86.0](https://github.com/KonghaYao/rs-board/releases/tag/v0.86.0)。下表记录 Linux AMD64 本地测试。原版 CLI 仍有六项与独立版不同。

| 检查 | 结果 |
| --- | --- |
| `mise run ci` | 188 项通过、0 失败、0 忽略，覆盖历史记录中的全部 161 项及 27 项新增测试。格式、Clippy 和关闭默认功能的两次构建检查通过 |
| 旧版与新版读写同一份数据 | SQLite 与真实 PostgreSQL 均通过。旧版写入消息、附件和租约，新版续租、完成和回复，切回旧版核对结果。[复验步骤](docs/model.md#升级与回退复验) |
| 原版 CLI 测试实际调用两个版本的 Rust 程序 | 两版各 153 通过、6 失败。按用例名称逐一比对，159 项均无变化 |
| 客户端与服务端交叉运行 | 两种客户端与两种服务端共四种组合，各 13 个流程通过 |
| Inspector 与浏览器 | 独立页面 12 项、嵌入页面 10 项、Chromium 工作流 12 项通过 |
| 原版 SQLite 数据导入 | 19 项通过，覆盖历史数据、重启、附件和幂等重试 |
| 多进程并发和重启 | SQLite、PostgreSQL 各 12 项通过，PostgreSQL 另跑上游协议套件 |
| 协议测试 | 两套工具与两种服务的四种组合，以及上游工具连接 Rust 与 PostgreSQL 共五组。每组 131 通过、0 失败、6 项授权条件跳过 |

[六项 CLI 差异](acceptance/README.md#cli-的六条未通过项)涉及五项 Vercel 项目、登录和部署相关的行为，以及一项原版 React 资源精确比较。保留上游断言和原有非零退出码。下方旧版报告中的原始 JSON 和日志只对应 0.86.0。

[0.87.0 逐组结果](acceptance/results/v0.87.0.json)列出了新增测试、交叉验收退出码和本地构建的二进制摘要。GitHub 发布的 Linux 包使用静态 musl 构建，发布包摘要见 Release 中的 `SHA256SUMS`。

## 历史记录 · rs-board 0.86.0 验收

本轮在 Linux AMD64 验收。对照版本为 [Board 5563ddc](https://github.com/vercel/board/tree/5563ddc49268c58dbf550dcdd6ab8f14f083ab32)。Rust 原生测试全部通过。原版 CLI 中有 6 个用例失败，尚不能宣称所有上游用例在 Rust 上通过。

| 检查 | 结果 | 证据 |
| --- | --- | --- |
| mise 2026.12.9、Rust 1.100.1 工作区 | 格式、Clippy、可选特性构建成功，161 通过，0 失败，0 忽略 | [ci.txt](acceptance/results/ci.txt) |
| 静态 musl 发行程序 | 解压后 13 个实用流程全部通过 | [package.txt](acceptance/results/package.txt) |
| 原版 CLI 用例实际调用 Rust | 153 通过，6 失败 | [逐项差异及复验步骤](acceptance/README.md) |
| 原版 Inspector 测试 | 独立服务 12 通过，挂载 10 通过 | [inspector.json](acceptance/results/inspector.json) |
| Chromium 141 真浏览器 | 12 个流程通过，含窄屏、无脚本、共享页面 | [browser.json](acceptance/results/browser.json) |
| CLI 与服务端互操作 | 4 种组合各 13 个流程通过，含一组纯上游对照 | [dogfood.json](acceptance/results/dogfood.json) |
| SQLite 旧数据升级 | 19 项通过，含重启、旧附件与幂等 | [upgrade.json](acceptance/results/upgrade.json) |
| 独立进程并发与重启 | 两个后端各 12 项通过，含竞争认领、重试与附件 | [SQLite](acceptance/results/durable-sqlite.json) 与 [PostgreSQL](acceptance/results/durable-postgres.json) |

### 协议

以下每组均为 131 项通过、0 项失败、6 项跳过。前一列指定运行检查的程序，后一列指定服务实现。上游工具对上游服务的结果作为对照。

| 测试程序 | 服务 | 记录 |
| --- | --- | --- |
| 上游 | 上游 | [JSON](acceptance/results/conformance-upstream-upstream.json) |
| 上游 | Rust | [JSON](acceptance/results/conformance-upstream-rust.json) |
| Rust | 上游 | [JSON](acceptance/results/conformance-rust-upstream.json) |
| Rust | Rust | [JSON](acceptance/results/conformance-rust-rust.json) |
| 上游 | Rust 与真实 PostgreSQL | [JSON](acceptance/results/durable-postgres-conformance.json) |

六项跳过都来自上游 grants 的条件，包括团队、查看者角色、应用身份、两种锁定场景与跨团队授权。各条原因保留在 JSON 的 detail 字段。

### 范围与差异

原版 CLI 有五条断言依赖已移除的 Vercel 账号、项目、部署保护及关联提示。另有一条检查内嵌 React 资源的精确内容，本版改由 Rust 渲染 HTML，并提供小型交互脚本。上述断言保持原样。上游原版 2,550 个测试在默认环境和真实 PostgreSQL 两轮覆盖，详情见[上游基线](acceptance/README.md#上游原版基线)。其中大量测试直接调用 TypeScript 内部接口，不能由这项基线推断 Rust 的通过数。

第三方 API 使用本地模拟端点。网页、第三方集成和可插拔接口的已测范围见[验收说明](acceptance/README.md)、[同步文档](docs/providers.md)及 [README](README.md)。本机 actionlint 1.7.12 校验了两份工作流。其他系统的实际构建结果以相应提交的 [GitHub Actions](https://github.com/konghayao/rs-board/actions) 为准。

### 复验存储

按[复验说明](acceptance/README.md#复验)准备独立上游目录以及 WORK、UP、BIN 环境变量。PostgreSQL 必须使用空的临时测试库，将连接串放入 BOARD_TEST_POSTGRES。

```sh
python3 acceptance/durable.py "$BIN" "$WORK/sqlite.json"
python3 acceptance/upgrade.py "$UP/dist/cli.mjs" "$BIN" "$WORK/upgrade.json"
python3 acceptance/durable.py "$BIN" "$WORK/postgres.json" --postgres --oracle "$UP/dist/cli.mjs"
```
