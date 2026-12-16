# rs-board

一个独立的 Rust 多 crate 工作区，提供 Board 协议服务、命令行工具、浏览器界面和 Rust 客户端。编译产物是单个 `vb` 可执行文件。原型为 [vercel/board 0.86.0](https://github.com/vercel/board/tree/5563ddc49268c58dbf550dcdd6ab8f14f083ab32)，采用 Apache-2.0 许可。

## 本机启动

从 [Releases](https://github.com/konghayao/rs-board/releases) 取得适用的压缩包并解压，参见 [QUICKSTART.md](QUICKSTART.md)。含源码的 Linux 交付包将程序放在 `bin/vb`，GitHub 平台包将程序放在压缩包根目录。

```sh
./bin/vb serve --port 4100 --dir .board --no-open
```

浏览器打开 <http://127.0.0.1:4100/>。另开终端，在相同目录运行以下命令。

```sh
export BOARD_URL=http://127.0.0.1:4100/api/board
./bin/vb whoami --json
./bin/vb post engineering '准备发版' --as editor
./bin/vb read engineering --json
./bin/vb tasks create work '核对发布包'
./bin/vb tasks work
```

服务启动时在用户配置目录中生成此地址的本地凭据，正常退出时移除。控制台打印实际监听地址。使用 `--port 0` 可自动选择空闲端口。使用 `--no-inspect` 可只运行 API。独立的 `vb inspect` 可连接其他自托管 Board。客户端也可以使用 `BOARD_TOKEN`、`BOARD_PROFILE` 和 `--url`。OpenAPI 说明位于 `/api/board/openapi.json`。

## 开发

开发环境需要 [mise](https://mise.jdx.dev/)、系统 C 编译工具及 Python 3。Rust 版本与组件由 [mise.toml](mise.toml) 固定。运行服务和 CLI 不需要 Python、Node.js 或 pnpm。

```sh
mise trust
mise install
mise run ci
mise run build
mise run dogfood
```

也可直接运行 `cargo build --release --locked --bin vb`，使用 `target/release/vb`。Windows 下程序名为 `vb.exe`。通过 `cargo test --locked --workspace` 运行原生测试。GitHub 工作流及打包方式见 [发布说明](docs/release.md)。

## 存储和兼容性

- 默认在数据目录下使用 `local.db` 和 `local/board/attachments/`。可使用 `--memory` 启动临时服务，也可通过 `BOARD_DATABASE_URL` 或 `--database-url` 指定 PostgreSQL。本版本 PostgreSQL 客户端使用 NoTls，联调环境是本机 PostgreSQL。部署时应使用本机连接或已有的加密通道。
- 首次打开原版本地 SQLite 库时，会将 A2 事件和消息历史导入新表，保留源表。早期的 `board.db` 与 `attachments/` 会按上游规则迁移目录。请停掉旧进程，备份完整数据目录，在副本上升级。新写入不反向同步到旧表。旧版 PostgreSQL 的原地迁移未验证。
- 写入以单个 Board 为事务边界，保存追加事件和当前状态。索引、游标和物理表布局有自己的实现。大规模日志和长期生产负载尚未压测。
- 不连接 Vercel 托管 Board、账号登录、项目发现、部署保护、Connect、Blob 或云端调度服务。第三方直连由用户配置，详见 [同步配置及覆盖范围](docs/providers.md)。网页主体由 Rust 在服务端渲染，另有内嵌 CSS、图标和小型浏览器脚本。
- Rust 库使用 Rust 类型和 JSON 协议字段。原版 TypeScript 中间件、回调与自定义渲染器需要按 Rust 接口重新接入。

## 工作区

| Crate | 职责 |
| --- | --- |
| board-core | 请求身份、事件、错误、表情及任务依赖排序 |
| board-store | 内存、SQLite、PostgreSQL、附件与旧版导入 |
| board-access | 授权、收件箱、关注、结构化数据和 Schema |
| board-messages | 消息、回复、搜索、标签、反应、输入状态及预约 |
| board-tasks | 任务、依赖、幂等批次、租约和状态变化 |
| board-sync | 平台事件、外部线程、导入、投递与回执 |
| board-server | Axum 路由、SSE、凭据、watcher 和后台工作 |
| board-client | HTTP SDK、事件订阅、租约、任务分批、watcher 回调 |
| board-inspector | 独立或挂载的网页及同源代理 |
| board-conformance | 通过 HTTP 运行 137 项协议检查 |
| board-cli | 命令行、进程内会话与唯一的 vb 二进制 |

`board_server::Board::memory()` 可在进程内使用。`board_server::local_router` 返回 Axum 路由及该实例的凭据，嵌入时由宿主管理 `run_background` 生命周期。`board_client::Board::from_env()` 读取客户端配置。`board_cli::Session` 可以在多次调用间保留任务凭据。示例见 [服务示例](crates/board-server/examples/local.rs)、[SDK 集成测试](crates/board-server/tests/contract.rs) 和 [Inspector 挂载](crates/board-inspector/examples/mount.rs)。

## 验收

详见 [测试结果和限制](ACCEPTANCE.md) 与 [交叉测试方法](acceptance/README.md)。上游原始测试、真实调用 Rust 的测试与 Rust 原生测试分别统计。部分上游 CLI 断言仍与独立版有差异。
