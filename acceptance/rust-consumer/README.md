# 从独立 Rust 项目调用 Board

这个应用有自己的 Cargo 工作区与锁文件。它只通过 `rs-board` 使用 Board，另用 Tokio 和 Axum 在本机启动 HTTP 服务。

在仓库根目录运行以下命令。脚本把应用复制到临时目录，用绝对路径引用当前检出的 SDK，复用仓库的构建目录。程序退出后临时工作区会自动删除。

```sh
python3 scripts/check_consumer.py
```

也可以直接运行这个项目。

```sh
cargo run --locked --manifest-path acceptance/rust-consumer/Cargo.toml
```

要验证已有的 Git 标签，可指定仓库和标签。脚本仅在临时副本中替换依赖来源并更新锁文件。

```sh
python3 scripts/check_consumer.py --git https://github.com/KonghaYao/rs-board --tag v0.90.0
```

验证尚未打标签的提交时，运行 `python3 scripts/check_consumer.py --rev <SHA>`。默认仓库为 `https://github.com/KonghaYao/rs-board`，也可以同时传入 `--git URL`。

应用创建一块内存 Board，并将它挂载到 `127.0.0.1` 的随机端口。进程内客户端与 HTTP 客户端各写入一次，再由另一端读取消息、回复、附件和任务结果。两端都检查事件游标和找不到消息时的错误码。应用也通过同一端口读取 Inspector 的 JavaScript 资源。程序不需要预先启动 `vb` 或提供令牌。
