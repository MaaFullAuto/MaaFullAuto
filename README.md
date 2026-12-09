# MAA Full Auto

**MAA Full Auto**（`MaaFullAuto/MaaFullAuto`）是一款面向 Windows 10/11 x64 的《明日方舟》简中官服全自动后台调度器与 WebUI，基于 [MaaCore](https://github.com/MaaAssistantArknights/MaaAssistantArknights) 原生动态库运行，结合森空岛库存/养成观测实现多账号全托管日常、智能选关刷理智、基建自动换产与加工站制造、活动推关/领奖/商店兑换与定期游戏维护。

## 核心特性

- **多账号、多模拟器与单模拟器队列轮换**：不同 MuMu 实例可并行执行；共用同一台 MuMu 时支持单轮队列（逐账号跑完整方案）和双轮队列（全员基建 → 基建重试 → 全员其余业务 → 重试），并自动核对换班后的森空岛进驻名单，错配自动补班。
- **三层策略继承与内置 WebUI**：`config.toml` → `profiles/<name>.toml` → `[[schemes]]` 三层继承，支持按日程/队列编排任务、一次性覆盖、前置任务衔接、实时日志（SSE）、告警中心，以及 Server酱 / 企业微信机器人通知。
- **受管 Core 自动更新（`core_mode`）**：无需手动配置 DLL 路径。默认 `core_mode = "patched"` 自动跟踪 [`MaaFullAuto/MaaCore-Patches`](https://github.com/MaaFullAuto/MaaCore-Patches) 最新 Release 并搭配官方基础资源与热更新，启用全部增强能力（明确源石碎片配方、活动商店结构化回执、Copilot 自动重开、保全原生编队等）；切换 `core_mode = "official"` 即可一键回退官方原版 Core。
- **智能规划与完整日常覆盖**：
  - `fight`：每周剿灭（含无代理自动作业补救）、自动保全派驻（`fight.sss = true`）、按库存目标与效率自动选关刷理智、活动任务领奖与活动商店兑换（自动判断垃圾时间）。
  - `infrast`：固定排班或 243 Expert 自动换产/搓玉，支持专职加工干员策略与九色鹿因果加工。
  - `credit` / `recruit` / `rewards`：信用访问与购物、公招与日常/限定池领奖。
  - `clearance` / `sss` / `stronghold_protocol`：活动首通/剧情/突袭/复刻补三星、按需保全派驻、卫戍协议。
- **桌面老板键与登录自启**：在交互桌面注册 `Alt+Q` 一键隐藏/恢复已配置账号绑定的运行中 MuMu；支持在 WebUI 中一键开关当前用户 Windows 登录自启。

## 快速开始

### 1. 使用安装包或已构建程序

在安装目录运行：

```powershell
.\planner-daemon.exe start
```

随后打开浏览器访问 `http://127.0.0.1:8765/maa-fullauto/webui/`（内置样例预览页：`/maa-fullauto/webui/preview/`）。

首次启动会在 `%LOCALAPPDATA%\MAA Full Auto` 自动初始化默认配置模板（不含账号，自动维护与自动清理默认关闭）：

```text
%LOCALAPPDATA%\MAA Full Auto\
├── config.toml            # 全局配置、日程与队列
├── profiles/<name>.toml   # 各账号配置与任务方案
├── auth/<name>.json       # 森空岛私有凭据（受 Windows ACL 保护）
├── infrast/<name>/        # 自定义基建排班 JSON（建议目录）
├── state/                 # SQLite 状态账本、操作证据与 daemon.log
└── runtimes/              # 受管 MaaCore、官方资源快照与可重建缓存
```

### 2. 从源码构建（Windows x64）

```powershell
cargo build --locked --workspace
.\target\debug\planner-daemon.exe start --config 'C:\MaaFullAuto\config.toml' --state-dir 'C:\MaaFullAuto\state'
.\target\debug\planner-daemon.exe ctl --state-dir 'C:\MaaFullAuto\state' daemon.status
.\target\debug\planner-daemon.exe ctl --state-dir 'C:\MaaFullAuto\state' daemon.stop
```

## 文档导航

### 用户文档

| 文档 | 内容 |
| --- | --- |
| [安装、启动与登录自启](docs/install.md) | 安装包说明、手动启停、Windows 登录自启、MuMu 启动与老板键 |
| [WebUI 使用与通知](docs/webui.md) | 页面功能、反向代理挂载、Server酱与企业微信机器人 |
| [配置与业务指南](docs/configuration.md) | 目录结构、三层继承、日程队列、加工站、Expert 基建、推关/保全/卫戍 |
| [配置字段参考](docs/config-schema.md) | 全部 TOML 字段类型、默认值与校验规则（附 [根配置模板](example.toml)） |

### 开发者与接口文档

| 文档 | 内容 |
| --- | --- |
| [架构与开发指南](docs/dev/architecture.md) | Workspace 分层、进程/DLL 边界、UI 探针与 Windows 安装包构建 |
| [规划与执行引擎](docs/dev/planning-and-execution.md) | 纯规划规则、Core 能力门禁、动态会话与回调证据归约 |
| [自定义任务节点](docs/dev/core-task-nodes.md) | `Planner@*` 任务图资产、私有模板约定与覆盖方式 |
| [运行层与维护](docs/dev/runtime-and-maintenance.md) | `core_mode` 快照、MuMu/GPU、APK/资源维护与缓存清理 |
| [控制 API 与持久化](docs/dev/control-api.md) | HTTP/RPC/SSE 接口、`planner-client`、`planner-auth` 与 SQLite 账本 |
| [Skland 客户端](docs/dev/skland-api.md) | `crates/skland-api` 认证、设备指纹缓存与角色观测 |
