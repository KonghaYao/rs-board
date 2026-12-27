# 验收记录与复验方法

测试基准为 [vercel/board @ 5563ddc](https://github.com/vercel/board/tree/5563ddc49268c58dbf550dcdd6ab8f14f083ab32)，对应 Board 0.86.0。运行交付的 Rust 程序不需要 Node.js、pnpm、Python 或浏览器自动化工具。这些工具用来运行原项目的测试和交叉验收。

## 直接验证 Rust 的结果

本轮复验使用 Linux x86-64 静态程序 `bin/vb`，SHA-256 为 `425959979d95c12a20609b7d22438eedc2ad0003bb48bc28cb5c2013d2cf30c4`。需要嵌入页面的测试另用同一份源码构建 `board-inspector` 的 `mount` 示例。

| 项目 | 通过 | 失败 | 记录 |
| --- | ---: | ---: | --- |
| 原版 Vitest 中实际启动 Rust CLI 的用例 | 153 | 6 | [cli.json](results/cli.json) |
| 原版独立 Inspector | 12 | 0 | [inspector.json](results/inspector.json) |
| 原版嵌入式 Inspector 路由 | 10 | 0 | [inspector.json](results/inspector.json) |
| Chromium 浏览器工作流 | 12 | 0 | [browser.json](results/browser.json) |
| Rust CLI 调用 Rust 服务 | 13 | 0 | [dogfood.json](results/dogfood.json) |
| 上游 CLI 调用 Rust 服务 | 13 | 0 | [dogfood.json](results/dogfood.json) |
| Rust CLI 调用上游服务 | 13 | 0 | [dogfood.json](results/dogfood.json) |

表中各项的统计单位不同。工作流包含多个操作，原版测试按 Vitest 用例计数。另跑了 13 个上游 CLI 调上游服务的对照工作流，全部通过。原版协议一致性、Rust 工作区测试及构建检查由项目根目录的验收说明单列。

原始 Vitest 报告见 [vitest-cli.json](results/vitest-cli.json) 和 [vitest-inspector.json](results/vitest-inspector.json)。本机仓库路径统一替换为 `<upstream>`。复验时可为 `cli.py` 和 `inspector.py` 追加 `--details 文件路径` 保存完整的本机报告，分享前请先检查其中的环境信息。

### CLI 的六条未通过项

测试未改动断言，也未跳过下表中的用例。`cli.py` 保留 Vitest 的非零退出码。

| 上游文件 | 原断言依赖的行为 | 当前差异 |
| --- | --- | --- |
| `cli.test.ts` | 未配置地址时提示团队 `--scope`，并给出对应的命令参数 | 独立版提示直接指定地址 |
| `cli.test.ts` | 到 Git 根目录查找关联的 Vercel 项目，再检查 Vercel 登录 | 已移除项目关联与登录 |
| `cli.test.ts` | 检测 Vercel Deployment Protection 并发送绕过密钥 | 已移除官方服务流程 |
| `cli.test.ts` | 跨域重定向后按 Vercel SSO 的响应报告地址与恢复命令 | 独立版不识别这条 SSO 路径 |
| `cli.test.ts` | 调用已退出登录的 `vercel` 命令并处理登录状态 | 独立版不调用该命令 |
| `cli-embedded.test.ts` | `/app.js` 与原版打包后的 React 应用逐字相同 | 页面由 Rust 渲染，包含独立的浏览器增强脚本 |

`spawn-cli.cjs` 在 Vitest 的子进程入口替换 `node src/cli/bin.ts` 与 `node dist/cli.mjs`，其余参数、工作目录、输入、测试服务与断言保留。14 个测试文件合计 229 项，其中 70 项未启动目标进程，归入 `without_subprocess`。每项的运行状态和调用次数列在 `covered` 中。测试准备或清理等未能匹配到特定用例的启动次数单独列为 `outside_named_tests`。

`inspector.py` 临时注册 Vitest 的测试夹具，在不改动上游文件的前提下把原测试创建的 URL、令牌和身份交给 Rust。它分别启动 `vb inspect` 和 `board-inspector` 的 `mount` 示例。对嵌入式接口，测试夹具将 Fetch 请求通过回环 HTTP 流转给 Axum，保留原 Host 和请求体。上游 Node 服务继续充当后端。

### Projects 浏览器验收

在仓库根目录构建当前分支的 `vb`，准备 Python Playwright 和 Chromium。脚本在临时目录启动 SQLite 服务，用浏览器创建项目、上传下载、编辑规则、关联讨论、移动资源、归档和恢复。它还会切换到窄屏深色模式，重启服务，并用 CLI 读回数据。

```sh
cargo build --locked --release --bin vb
python acceptance/projects_browser.py target/release/vb
```

可追加 `--browser /path/to/chromium` 指定本地浏览器。Windows 下使用 `target/release/vb.exe`。该脚本独立于下方上游兼容性用例。

[项目协作图解](../docs/projects-workflow.md)还演示了如何在项目、频道讨论、任务和 CLI 之间交接工作。下面的脚本在独立临时库中模拟开发和 QA，检查任务依赖、报告移动、重启后下载和归档恢复。省略 `--screenshots` 可以只跑断言。

```sh
python3 acceptance/projects_workflow.py target/release/vb --screenshots target/projects-workflow
```

### 实际使用验收

`dogfood.py` 为每对客户端和服务端分配独立的临时目录与随机端口。它验证多身份中文发帖回复、重复提交、条件回复冲突、消息修订、标签与检索、二进制附件往返、跨进程等待、输入状态、定时消息真实送达与取消、收件箱、批量任务依赖、四个工作进程竞争同一任务以及重启后数据恢复。

`browser.py` 通过 Playwright 操作 Chromium，另用 CLI 读回消息和任务，覆盖创建频道、浏览器上传和下载、回车回复、反应、编辑、认领任务、续租及完成、输入状态、实时更新保留草稿、预约与取消、身份切换、收件箱、移动窄屏深色布局以及禁用 JavaScript 时发帖。还验证了在 `/board` 下挂载的共享页面中选择身份并发帖。临时截图可以用 `--screenshots` 保存。浏览器验收没有覆盖原 React 应用的每个组件和每种交互。

## 复验

在解压后的工作区根目录执行。请将原版测试仓库放在独立目录中。以下以 Linux 或 macOS 的 shell 为例。复验使用 Node.js 24.24.0、pnpm 11.23.0 和 Python 3。浏览器用例还需要 Playwright 和 Chromium。

```sh
WORK="$(mktemp -d)"
git clone https://github.com/vercel/board.git "$WORK/upstream"
git -C "$WORK/upstream" checkout --detach 5563ddc49268c58dbf550dcdd6ab8f14f083ab32
(
  cd "$WORK/upstream"
  pnpm install --frozen-lockfile
  pnpm build
  pnpm typecheck
)
UP="$WORK/upstream/packages/board"
BIN="$PWD/bin/vb"
cargo build --locked -p board-inspector --example mount
cargo test --locked -p board-inspector
```

如果要验证自己从源码构建的程序，可执行 `cargo build --locked --release -p board-cli --bin vb`，再将 `BIN` 设为 `"$PWD/target/release/vb"`。

```sh
python3 acceptance/dogfood.py "$WORK/dogfood.json" --native "$BIN" --oracle "$UP/dist/cli.mjs"
python3 acceptance/inspector.py "$UP" "$BIN" "$WORK/inspector.json" --mount target/debug/examples/mount
python3 acceptance/conformance.py "$UP/dist/cli.mjs" "$BIN" "$WORK/conformance.json"
python3 acceptance/cli.py "$UP" "$BIN" "$WORK/cli.json"
```

仅做原生 Rust 自测时，`dogfood.py` 可省略 `--oracle`。浏览器复验可以使用单独的临时 Python 环境。

```sh
python3 -m venv "$WORK/browser"
"$WORK/browser/bin/python" -m pip install playwright
"$WORK/browser/bin/python" -m playwright install chromium
"$WORK/browser/bin/python" acceptance/browser.py "$BIN" "$WORK/browser.json" --mount target/debug/examples/mount
```

如果机器已经有可用的 Chromium，可用 `--browser /path/to/chromium` 指定路径。本次使用 Chromium 141 无头浏览器。

## 上游原版基线

[upstream.json](results/upstream.json) 记录原版构建、类型检查、默认测试、超时重试和真实 PostgreSQL 补测。[upstream-vitest.txt](results/upstream-vitest.txt) 收录三次复验输出。首次 `pnpm check` 中构建和类型检查通过，`test/slack-files.test.ts` 一项模拟下载超过默认 5 秒。将 Vitest 用例超时设为 30 秒后，该文件 19 项全部通过。完整重跑 152 个文件，2,548 项通过，0 项失败，2 项按上游条件跳过。

默认后端为 PGlite。`test/postgres.test.ts` 第 405 行的数据库升级测试和第 446 行的连接池生命周期测试要求真实 PostgreSQL。另在独立 PostgreSQL 实例上运行该文件与 `test/tables.test.ts`，两条都通过，本轮共 85 项通过。此轮仅跳过第 384 行只在 PGlite 上运行的权限提示用例，该项已在默认轮通过。两轮存在重叠，合计覆盖原版全部 2,550 项。这些是上游 TypeScript 项目的结果。

```sh
(
  cd "$UP"
  CI=1 RAYON_NUM_THREADS=3 pnpm exec vitest run --maxWorkers=3 --testTimeout=30000
)
```

以下命令创建一次性的本地 PostgreSQL 集群，仅在回环地址监听。需有 `initdb`、`pg_ctl`，以普通用户运行。测试会创建和清理临时数据库，请勿指向现有业务数据库。

```sh
(
  set -e
  initdb -D "$WORK/pg" -A trust --locale=C -E UTF8
  pg_ctl -D "$WORK/pg" -l "$WORK/postgres.log" -o "-h 127.0.0.1 -p 45433 -k ''" -w start
  trap 'pg_ctl -D "$WORK/pg" -m fast -w stop' EXIT
  export TEST_DATABASE_URL="postgres://$(id -un)@127.0.0.1:45433/postgres?sslmode=disable"
  cd "$UP"
  CI=1 RAYON_NUM_THREADS=3 pnpm exec vitest run --maxWorkers=3 --testTimeout=30000 test/postgres.test.ts test/tables.test.ts
)
```
