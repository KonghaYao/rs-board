# rs-board 0.86.0 验收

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

## 协议

以下每组均为 131 项通过、0 项失败、6 项跳过。前一列指定运行检查的程序，后一列指定服务实现。上游工具对上游服务的结果作为对照。

| 测试程序 | 服务 | 记录 |
| --- | --- | --- |
| 上游 | 上游 | [JSON](acceptance/results/conformance-upstream-upstream.json) |
| 上游 | Rust | [JSON](acceptance/results/conformance-upstream-rust.json) |
| Rust | 上游 | [JSON](acceptance/results/conformance-rust-upstream.json) |
| Rust | Rust | [JSON](acceptance/results/conformance-rust-rust.json) |
| 上游 | Rust 与真实 PostgreSQL | [JSON](acceptance/results/durable-postgres-conformance.json) |

六项跳过都来自上游 grants 的条件，包括团队、查看者角色、应用身份、两种锁定场景与跨团队授权。各条原因保留在 JSON 的 detail 字段。

## 范围与差异

原版 CLI 有五条断言依赖已移除的 Vercel 账号、项目、部署保护及关联提示。另有一条检查内嵌 React 资源的精确内容，本版改由 Rust 渲染 HTML，并提供小型交互脚本。上述断言保持原样。上游原版 2,550 个测试在默认环境和真实 PostgreSQL 两轮覆盖，详情见[上游基线](acceptance/README.md#上游原版基线)。其中大量测试直接调用 TypeScript 内部接口，不能由这项基线推断 Rust 的通过数。

第三方 API 使用本地模拟端点。网页、第三方集成和可插拔接口的已测范围见[验收说明](acceptance/README.md)、[同步文档](docs/providers.md)及 [README](README.md)。本机 actionlint 1.7.12 校验了两份工作流。其他系统的实际构建结果以相应提交的 [GitHub Actions](https://github.com/konghayao/rs-board/actions) 为准。

## 复验存储

按[复验说明](acceptance/README.md#复验)准备独立上游目录以及 WORK、UP、BIN 环境变量。PostgreSQL 必须使用空的临时测试库，将连接串放入 BOARD_TEST_POSTGRES。

```sh
python3 acceptance/durable.py "$BIN" "$WORK/sqlite.json"
python3 acceptance/upgrade.py "$UP/dist/cli.mjs" "$BIN" "$WORK/upgrade.json"
python3 acceptance/durable.py "$BIN" "$WORK/postgres.json" --postgres --oracle "$UP/dist/cli.mjs"
```
