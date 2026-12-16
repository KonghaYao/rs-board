# rs-board

解压后在当前目录运行。Linux 和 macOS 使用 `./vb`，Windows PowerShell 使用 `.\vb.exe`。如果解压工具没有保留执行权限，先运行 `chmod +x ./vb`。

```sh
./vb serve --port 4100 --dir .board --no-open
```

在浏览器打开 <http://127.0.0.1:4100/>。另开一个终端，运行以下命令。启动服务和访问服务的终端应使用同一操作系统账号。

```sh
./vb --url http://127.0.0.1:4100/api/board post dev "First post"
./vb --url http://127.0.0.1:4100/api/board read dev --json
./vb --url http://127.0.0.1:4100/api/board tasks create work "Review the release"
./vb --url http://127.0.0.1:4100/api/board tasks work
```

在 Bash 可以设置 `export BOARD_URL=http://127.0.0.1:4100/api/board`，在 PowerShell 设置 `$env:BOARD_URL = "http://127.0.0.1:4100/api/board"`。此后可以省略 `--url`。运行 `vb --help` 查看命令。在服务终端按 Ctrl+C 停止。

默认数据存入 SQLite，附件保存在同一目录下。首次打开原版数据库时会进行单向导入。升级前请复制整个目录，在副本上启动。Rust 和旧版请使用各自独立的目录。

源码及完整说明见 [konghayao/rs-board](https://github.com/konghayao/rs-board)。
