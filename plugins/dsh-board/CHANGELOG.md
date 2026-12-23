# Changelog

## 0.3.0 — Board-driven agent management v1 (2026-12-23)

- Board 写入默认身份改为调用者 DSH agent 名（root `lead`，子代理为成员 handle）；人类 owner 保留在「我的身份」。
- 持久成员注册表：`members` 集合 + `board_member` 工具 + 「成员」成员视图；支持 role、instructions、DSH `agent_preset`、agentOptions；从已有 agent actor seed。
- `board_task.assignee` 必须是已注册成员；只有被指派成员可以 claim。
- Board 自动派发：ready 指派任务、依赖完成、release/needs 后自动启动或复用成员 subagent；记录 `task.dispatch`；`lead` 不派发；`board_task action=dispatch` 强制重派。
- 自动派发复用当前 root 下同名成员 subagent；找不到时以成员 handle 启动；支持 `subagentProvider`（默认 `spawn`）和 `autoDispatch` 配置。
- 17 个纯 Node 测试；isolated/live DSH dogfood。
- 安装/升级/数据迁移说明补充到 README。

## 0.2.0 — DSH-native Board

- 初始 DSH 原生 Board：storage domain `dsh_board`、会话镜像、Board tools、右侧栏表格视图、任务/收件箱/频道/成员/定时消息/事件/监听器/数据结构/权限、旧 Board 快照导入与原生定时消息。
