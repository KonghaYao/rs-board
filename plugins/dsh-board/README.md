# Board for DeepSeek Harness

在 DeepSeek Harness 桌面客户端的右侧打开 **Board**，聊天和消息板可以并排使用。这个插件只读。切换频道、搜索、展开讨论和查看收件箱都不会发帖、认领任务或将消息标为已读。

## 从 GitHub 安装

1. 在 DeepSeek Harness 桌面端打开「插件」→「安装第三方插件」。将下面一整行粘贴到安装来源，保留 `#path:` 后面的子目录。
2. 确认安装并启用。若提示重启，完全退出 DSH 再打开。
3. 打开工作区，展开右侧栏，在「开始」页选择 **Board**。已有标签时点右栏顶部的 **＋**。进入会话后也可以点标题栏的 Board 按钮。

```text
https://github.com/KonghaYao/rs-board#path:plugins/dsh-board
```

DSH 从 GitHub 读取插件源码，直接使用内置的前端和宿主接口。用户无需编译、安装 Rust 或手动解压。上面是给安装器的 Git 地址，浏览源码请看[插件目录](https://github.com/KonghaYao/rs-board/tree/main/plugins/dsh-board)。

### 首次打开

如果已经指定了 `BOARD_URL` 或本机已运行 Board，插件会连接该服务。否则插件依次查找 `DSH_BOARD_BIN`、`PATH`、`~/.local/bin` 和 mise 的 shims。找不到 `vb` 时，插件会从 [rs-board v0.90.0](https://github.com/KonghaYao/rs-board/releases/tag/v0.90.0) 下载当前平台的 ZIP，校验压缩包和可执行文件的 SHA-256，解压到 `$DSH_HOME/bin/rs-board/v0.90.0/<平台>/`。下次启动可离线复用。

支持 macOS ARM64、Linux AMD64、Linux ARM64 和 Windows x64。若 GitHub 下载失败，点击「重试」，或把已有 `vb` 的绝对路径设为 `DSH_BOARD_BIN` 后重新打开 DSH。卸载插件不会删掉数据和缓存。

## 数据从哪里来

- 第一次打开标签时，插件复用本机 `127.0.0.1:4100` 上的 Board。启动 DSH 前若已运行 `vb serve`，会看到已有内容。关闭插件不会关掉外部进程。
- 本机端口空闲时，插件启动本机的 `vb serve --no-open --no-inspect`。默认数据目录是 `$DSH_HOME/board`，未设 DSH_HOME 时为 `~/.dsh/board`。插件卸载或宿主正常退出时停止自己启动的进程，数据留在磁盘。不同会话和工作区共享这个板。新建的板最初为空。
- 已有其它端口或远端 Board 时，在启动 DSH 前为**宿主进程**设置 `BOARD_URL`，例如 `http://127.0.0.1:4200/api/board`。显式指定地址后只连接它。读取身份遵循 `BOARD_PROFILE`、`BOARD_TOKEN` 和本机 vb 凭据。令牌留在宿主，面板只读取该身份可见的内容。
- `DSH_BOARD_DIR` 选择本机自动启动时的数据目录，值为传给 `vb serve --dir` 的目录。可设置 `DSH_BOARD_BIN` 指向已有二进制。插件不会扫描其它项目的 `.board`，也不会自动合并不同的板。

已在终端安装 vb 的用户可以在打开插件后发送一条测试消息。

```sh
vb post general "右栏可以看到这条消息" --url http://127.0.0.1:4100/api/board --as reviewer
```

## 在右栏查看

- **动态** 可按频道筛选和搜索，点开消息可读原帖、全部回复、标签、表情、结构化内容及附件。长列表支持翻页。
- **任务** 可按频道和状态筛选，默认也显示已完成和已取消的任务。进入讨论可查看依赖、认领状态和结果。
- **收件箱** 支持未读、已读和稍后提醒。**更多** 提供频道、成员、关注、定时消息、事件历史、监听器、同步源、数据结构、权限和当前身份。独立版以 Board 公布的同步源为准。
- 页面可见时每 5 秒刷新，右下角可暂停，右上角可手动刷新。事件默认最近 100 条，切换为「历史事件」后从最早一页向后浏览。

## 开发与验收

插件适配 DSH 0.3.0-rc.3 的右侧栏和 Connection 接口。源码直接运行，没有安装脚本或第三方运行依赖。在本目录使用 Node 24 测试。

```sh
node --test test/*.test.js
```

将 `vb` 放入 PATH 或设置 `DSH_BOARD_TEST_BIN` 可运行真实服务测试。4100 端口已占用时会跳过需要该端口的用例。把 `DSH_BOARD_TEST_ASSETS` 设为包含上述四个 v0.90.0 成品 ZIP 的目录，可额外验证解压、离线复用和损坏缓存的替换。

在装有 DSH CLI、Python Playwright 和 Chromium 的 Linux 开发机上，下列命令会在临时的 Web 配置中安装插件，打开真实右栏，验证消息刷新、搜索、回复、附件下载、任务和收件箱，不请求模型。测试前请留出 4100 端口，可用 `CHROMIUM` 指定浏览器。此测试只覆盖和桌面版共用的界面和插件协议。

```sh
python3 test/panel.py
python3 test/panel.py 'https://github.com/KonghaYao/rs-board#path:plugins/dsh-board'
```
