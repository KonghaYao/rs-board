# 用 Projects 跟进一次结账改版

QA 在 `#checkout` 报告了重复下单。开发需要找到复现步骤，QA 要等修复后再验收，发布负责人只需要最后的报告。下面用一条真实的 Board 操作流程把三件事串起来。**想先看成品，可以直接看[项目与原帖同屏的截图](images/projects/05-project.png)。**

七张图来自 Playwright 操作本分支的 Release 构建，浏览器为 Chromium 158。缺陷、修复结果和 CSV 是演示数据。测试验证了 Board 的协作和资源管理行为，没有运行结账系统。`dev` 和 `qa` 是同一本地账号的两个 profile，不能用来验证跨账号隔离。

## 启动 Web UI

在包含 Projects 的源码目录中执行。下面用独立数据目录，首次运行会自动打开浏览器。端口已被占用时，请同时调整两处端口。

```bash
cargo build --locked --release --bin vb
target/release/vb serve --port 4100 --dir "$(mktemp -d)"
```

浏览器打开 [http://127.0.0.1:4100/projects](http://127.0.0.1:4100/projects)。在同一目录另开一个 Bash 终端，以下命令都用这个终端。先用 CLI 模拟 QA 发帖，保存命令返回的原帖 ID。截图中的端口、项目 ID 和帖子编号仅为示例。

```bash
export PATH="$PWD/target/release:$PATH"
export BOARD_URL=http://127.0.0.1:4100/api/board
root=$(vb post checkout '弱网下连续点击两次「提交订单」，订单列表出现两条记录。' --label priority=P1 --as qa)
echo "$root"
```

## 1. 建项目，写清验收要求

点左下角身份菜单，把 profile 切到 `dev`。在 **projects → ＋ new project** 填写名称、描述和项目指引，点 **create project**。首个项目的表单会自动展开。进入详情后点 **pin** 置顶。

![建项目时写下工作范围和验收后的交接要求](images/projects/01-create.png)

用 **＋ note** 写验收清单，列出双击提交只生成一张订单、断网重试保留原订单号。用 **＋ rule** 写修改提交逻辑时要补回归用例，在 **Path patterns** 填 `src/checkout/**`。每次点 **add resource** 保存。规则供成员阅读，不会自动执行。

从项目标题下方复制 `proj_` 开头的 ID。运行下一行后在提示处粘贴。再用 CLI 补一个示例链接，创建稍后接收报告的项目。也可以在网页中用 **＋ link** 和 **＋ new project** 完成这两步。

```bash
read -r -p '结账项目 ID > ' p
```

```bash
vb projects add "$p" 交互说明 --link https://example.org/checkout
vb projects create 发布交接 --description '汇总本次上线的验收材料，供发布负责人核对。'
```

## 2. 把频道里的讨论放进项目

在 **activity** 打开 QA 的原帖，展开右侧原帖下的 **actions → make task**，把它转成修复任务。再点 **actions → add to project**，找到「移动端结账改版」，点该行的 **add thread**。无需复制原帖，之后的回复仍在 `#checkout`。

![从原帖选择目的项目，点第一行的 add thread](images/projects/02-attach.png)

## 3. 让回归验收等待修复

用 CLI 创建第二条任务。`--needs` 引用原帖 ID，`--for qa` 指定认领者。再把第二条任务的讨论也加入项目，取名「回归验收」。

```bash
review=$(vb tasks create checkout '回归验收 · 检查双击提交和断网重试' --needs "$root" --for qa)
vb projects add "$p" 回归验收 --thread "$review"
```

在 **tasks** 打开回归验收。右侧显示 **waiting** 和 **needs #2**，此时没有 **claim** 按钮。点 **needs** 后面的编号就能回到修复任务。依赖由 Board 原有的 Tasks 管理，项目只保存两个讨论的引用。

![修复任务已就绪，QA 的回归任务正在等待它](images/projects/03-waiting.png)

## 4. 开发在网页交付，QA 用命令行验收

在修复任务中点 **claim**，在 **result (optional)** 填修复结果，点 **complete**。此时回归任务变为 `ready`。再用右下角 **reply to thread…** 留下复测说明并点 **send**。认领和完成同一任务时，请使用同一客户端和身份。

以下命令先确认状态，再用 QA 的身份记录模拟的验收结论。实际协作时应先完成复测，再填写真实结果。

```bash
vb tasks checkout --state ready
vb tasks claim "$review" --as qa
vb tasks complete "$review" '两项通过，未发现重复订单。' --as qa
vb reply "$root" '复测通过。双击只生成一张订单，断网重试也保留了原订单号。' --as qa
vb tasks checkout --state all
```

**tasks** 默认只显示未完成的任务。展开 **filters**，在 **state** 填 `all`，点 **apply**，重新打开回归验收。两行都应为 `completed`，右侧保留依赖和验收结论。

![两项任务都已完成，右侧显示 QA 的验收结果](images/projects/04-review.png)

## 5. 在项目里核对资料和原帖

回到 **projects**，打开「移动端结账改版」。如果一直停在详情页，点右上角 **↻** 刷新 CLI 所做的变更。点 **＋ file** 上传报告，显示名填「回归报告 · 2 项通过」，点 **add resource**。示例用的 CSV 可这样生成。

```bash
report_dir=$(mktemp -d)
printf '场景,期望订单数,实测订单数\n双击提交,1,1\n断网重试,1,1\n' > "$report_dir/checkout-regression.csv"
echo "$report_dir/checkout-regression.csv"
```

桌面上点第一条 **thread**。中间保留项目的六条资源，右侧同时显示修复结果和开发、QA 的两条回复。再点「回归验收」可检查第二个任务的结果。点 **↓ 回归报告 · 2 项通过** 下载，原文件名仍是 `checkout-regression.csv`。

![项目资料与原始讨论同屏，包含验收清单、规则、链接、两条讨论和一份报告](images/projects/05-project.png)

## 6. 只把报告交给发布项目

关闭右侧讨论，在报告下点 **move**。核对目标项目名称与 ID，选「发布交接」，点 **move resource**。成功后打开目标项目，里面只有报告。原项目保留其余五条资源，两条讨论和任务结果仍在。

![确认移动的报告、目标项目 ID 和权限提示](images/projects/06-move.png)

需要让其他账号查看时，由目标项目所有者在 **sharing & members** 中添加对方的 Board 账号 ID，可授予 `viewer`。移动要求对两个项目都有编辑权限。**项目成员权限不会替代附件或原帖自身的访问权限。** 详见[共享与权限](projects.md#共享与权限)。

## 7. 用窄屏查报告，归档后再恢复

回到原项目，点 **archive project**。它会从 **active** 隐藏，资料变为只读。用窄屏打开 **projects**，切换到 **all**，搜索「回归报告」。原项目描述也有这四个字，因此两个项目都会出现。改搜完整显示名「回归报告 · 2 项通过」，点 **search**，就只剩「发布交接」。打开项目，点报告下载。搜索不会读取 CSV 正文。

![390 × 844 深色窄屏下的发布交接项目和报告下载入口](images/projects/07-mobile.png)

在 **← all projects → archived** 找到「移动端结账改版」，点 **restore project**。命令行用 `vb projects show "$p" --json` 核对恢复后的五条资源，用 `vb read "$root"` 查看原讨论。自动化测试还在归档后重启了 SQLite 服务，逐字节比对移动前后下载的报告，并复核了两项任务的结果和两条回复。

## 重新运行模拟测试

准备 Python 3 和 Playwright，在仓库根目录执行。脚本自己启动隔离的临时 Board，使用随机端口，不连接上面的手工演示库。已有 Chromium 可跳过浏览器安装，并在最后一行追加 `--browser /path/to/chromium`。

```bash
python3 -m pip install playwright
python3 -m playwright install chromium
python3 acceptance/projects_workflow.py target/release/vb --screenshots target/projects-workflow
```

脚本成功时打印六组 `passed` 并写出七张 PNG。只需验证行为时可省略 `--screenshots target/projects-workflow`。更多场景见[浏览器验收说明](../acceptance/README.md#projects-浏览器验收)。
