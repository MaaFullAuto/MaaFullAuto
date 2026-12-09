# 控制 API、本机工具与 SQLite 持久化

## 认证与传输边界

- **状态目录与单实例锁**：状态目录拒绝 symlink/junction/reparse point，DACL 仅允许当前用户、SYSTEM 与 Administrators；每用户全局命名 mutex 阻止同一用户启动第二个 daemon。
- **控制端点（`POST /rpc`、`GET /events`）**：daemon 在私有 `control.json` 原子发布随机 loopback 端口与每代 256-bit `Bearer` token（退出时移除）。客户端严格直连 `127.0.0.1`，禁用代理与重定向。
- **WebUI 端点（`/api/rpc`、`/api/log-events`）**：默认监听 `127.0.0.1:8765/maa-fullauto/webui/`，开放日常控制、可组合调度、配置保存、日志/告警、自启/认证与通知配置；`daemon.stop/restart`、`config.replace`、`execution.run` 仅限认证控制端点。
- **请求/响应协议**：JSON 请求体 `{"request_id":"...","method":"...","params":{}}`，严格拒绝未知字段；响应为 `{"request_id":"...","ok":true,"result":...}` 或含固定错误码（`invalid_request` / `unauthorized` / `not_found` / `conflict` / `invalid_config` / `unavailable` / `deadline_exceeded` / `internal_error` / `cancelled` / `busy`）的结构化错误，绝不回显凭据、token 或原始第三方正文。
- **幂等与并发配额**：异步写命令要求 `idempotency_key`（≤ 200 UTF-8 字节），断线重发返回同一 ACK；控制与 Web 监听器各有 16 个普通请求槽位与 32 个 SSE 槽位，SSE 业务事件与网页日志各最多 8 个订阅。

## 主要 RPC 方法

### 守护进程、配置与查询

| 方法 | 说明 |
| --- | --- |
| `api.describe` / `daemon.status` | 查询可用能力、进程代次、配置状态、活跃运行、维护时钟/免检与待就绪实例 |
| `daemon.stop` / `daemon.restart` | 排空或合作取消（`force: true`）并等待旧进程真实退出 |
| `config.get` / `config.reload` / `config.validate` / `config.replace` | 读取、重载、校验或替换 `config.toml` 与 `profiles`（支持 `expected_revision`） |
| `config.summary` / `profile.save` / `profile.delete` / `planning.save` / `settings.save` | WebUI 原子读写配置视图（含账号改名/复制/遗留数据清理与日程队列保存） |
| `account.authenticate` / `account.overview` / `account.history` / `account.reveal_log` | 账号森空岛认证、状态摘要、最近 200 条历史索引与定位回调日志 |
| `integrations.get` / `integrations.save` | 读写 Server酱 与企业微信配置（仅回环访问，凭据只写不回显） |
| `startup.get` / `startup.set` | 查询或切换当前用户 Windows 登录自启 |
| `profile.list` / `emulator.list` | 查询账号列表或只读观测 MuMu 实例 |
| `operation.get` / `operation.find` / `operation.list` / `operation.cancel` | 查询或取消异步操作 |
| `logs.list` / `event.list` / `alert.list` | 分页查询展示日志（`daemon` / `profile:<name>`）、可回放事件与内存活跃告警 |

### 日常调度、可组合控制与维护

| 方法 | 说明 |
| --- | --- |
| `daily.run` / `schedule.run` / `queue.run` / `queue.get` | 触发单账号方案、整条日程或队列批次（支持 `preemptible` 让位与 `after` 前置衔接） |
| `daily.next` / `daily.status` / `daily.get` / `daily.stop` | 查询日常排期、基建复核状态或停止运行中的日程及后续重试 |
| `daily.pause` / `daily.skip` / `daily.postpone` / `daily.retry` / `daily.retry_now` | 暂停排期、跳过/推迟单次窗口、手动重试失败项或提前触发等待中的重试 |
| `daily.override.set` / `list` / `clear` | 为下一次日程设置/查询/清除一次性方案、任务列表或策略补丁覆盖 |
| `daily.followup.list` / `cancel` | 查询或取消等待前置日程/批次进入终态的后置动作 |
| `infrast.orundum.get` / `infrast.orundum.request` | 查询或登记 Expert 基建搓玉进入意图 |
| `execution.run` | 在指定实例提交一次性原生 Core 任务与附件（仅认证控制端；拒绝 `Depot` 任务） |
| `runtime.ensure` / `runtime.prepare` / `resource.prepare_and_check` / `resource.update` | 显式检查/准备 Core、基础资源与热更新 |
| `activity.fetch` / `assets.prepare` / `game.inspect` / `news.collect` / `cache.clean` / `account.context.fetch` | 显式维护与观测任务 |

### 日常重试与基建复核规则

- **自动重试**：独立日常对可重试失败按 5 / 10 / 15 分钟延迟重试，队列成员追加到本阶段队尾，均最多 3 次且受原窗口约束；每轮保留已完成与跳过项的回执。
- **基建换班复核**：带固定名单的基建完成后，按前 10 分钟每分钟一次、之后每 5 分钟一次（最长 60 分钟）轮询森空岛；须观察到两份时间戳递增且差异一致的有效快照才确认错配并触发补班（最多 3 次；双轮队列中基建补班可促使运行中的其它业务在检查点让位）。
- **退出隔离与恢复**：执行器发出终态消息 5 秒仍未退出时发出 `executor_exit_stalled` 并强制终止；无法确认进程退出时进入 `recovery_required` 保留占用与 pins，重启后依据持久化的 PID 与进程创建时间核验回收。

## 本机辅助进程

- **`planner-client.exe`**：单次 JSON stdin/stdout 本机桥接工具（最大 2 MiB，不通过命令行传递凭据或 TOML），支持在 daemon 在线或离线状态下调用 `snapshot.get`、`config.initialize`、`profile.save/delete`、`settings.save`、`planning.save`、`daemon.start/stop/restart/status`、`emulator.list`、`auth.verify` 等方法。
- **`planner-auth.exe`**：独立一次性森空岛认证进程（无命令行参数，stdin 接收单个 ≤ 16 KiB JSON `{"phone","password","auth_dir","profile"}`，5 秒内关闭 stdin，网络阶段 45 秒上限），认证成功后以私有 ACL 与原子替换写入 `<auth_dir>/<profile>.json`，不向日志或 stdout 输出敏感内容。

## SQLite 状态与账本布局

默认状态目录为 `%LOCALAPPDATA%\MAA Full Auto\state\`：
- `state/daemon.log`：按 UTC 日期轮转并保留 24 小时的 daemon 诊断日志。
- `state/state/state.db`：启用 SQLite WAL、`synchronous=FULL` 与外键约束，由 `state.lock` 保证单写者；含 `operations`、`facts`、`configurations`、`config_edit`、`events`、`logs`（保留最近 10,000 条展示日志）、`sequences` 七张表。
- `state/operations/`：各操作的冻结输入、回调日志 `callbacks.jsonl` 与执行报告归档。

### 主要账本事实（`facts` 表）

| Namespace | 用途 |
| --- | --- |
| `ledger.stage` | 有回调/白色标记证据的普通战斗、突袭与剧情完成事实 |
| `ledger.reopen` | 复刻活动当期窗口内的实机通关记录（按账号、活动 ID 与时间窗隔离） |
| `ledger.credit_fight` / `ledger.friend_visit` | 按上海 04:00 游戏日记录助战 OF-1 三星与好友线索上限（`VisitLimited`） |
| `ledger.sss_season` / `ledger.sss_proxy_shortage` | 保全派驻当前赛季周期进度累计与全权委托券不足当日冷却 |
| `daily.intent` / `daily.intent.history` | Expert 基建搓玉意图状态机（`pending` / `applying` / `uncertain` / `rejected`） |
| `planning.last_trigger` | 各日程上次触发时间（日程改名时同步迁移） |

空闲 actor 每分钟根据可信活动表窗口清理已完全结束活动的通关、复刻、商店、领奖、ROI 事实及其独占素材缓存，不删除仍被活跃或未归档任务引用的数据。
