# 配置与业务指南

全部字段类型、默认值与校验规则见 [配置字段参考](config-schema.md)，根配置初始模板见 [`example.toml`](../example.toml)，账号示例见 [`examples/profiles/example.toml`](../examples/profiles/example.toml) 与 [`examples/profiles/reference.toml`](../examples/profiles/reference.toml)。

## 工作区目录结构

默认用户数据目录为 `%LOCALAPPDATA%\MAA Full Auto`：

```text
%LOCALAPPDATA%\MAA Full Auto\
├── config.toml            # daemon 全局设置、全局默认策略、日程与队列
├── profiles/<name>.toml   # 各账号配置（文件名须与账号 name 一致，不递归扫描）
├── auth/<name>.json       # 森空岛私有认证文件
├── infrast/<name>/        # 自定义基建排班 JSON（建议路径）
├── state/                 # SQLite 状态库、操作归档与 daemon.log
└── runtimes/              # 受管 Core、官方资源快照与可重建缓存
```

- daemon 级相对路径以 `config.toml` 所在目录为基准；基建排班等业务相对路径以声明该字段的 TOML 文件所在目录为基准；`~` 展开为当前用户主目录。
- 面向用户的 TOML 配置严格拒绝未知字段、非法时间、重复身份或非法组合。直接编辑磁盘文件后，可执行 `planner-daemon.exe ctl config.reload` 重载（校验失败时保留当前生效配置）。

## Core 模式（`core_mode`）

在 `config.toml` 顶层通过 `core_mode` 选择受管 `MaaCore.dll` 更新源，无需手动维护 DLL 路径：

- `core_mode = "patched"`（默认）：自动检查并更新 `MaaFullAuto/MaaCore-Patches` 最新 Release 的补丁版 `MaaCore.dll`，同时自动准备官方基础资源与热更新，启用全部完整功能。
- `core_mode = "official"`：自动检查并更新官方 `MaaAssistantArknights` 最新稳定版。缺少补丁能力的业务（如明确源石碎片配方、活动商店结构化购买、保全原生编队等）会在提交前返回明确的 `core_patch_required:*` 不可重试错误。

## 三层策略继承

业务策略按 **`config.toml` → `profiles/<name>.toml` → `[[schemes]]`** 逐层继承覆盖：
- 未填写的字段继承上层；显式填写的 `false`、`0`、`[]`、`{}` 参与覆盖。
- 数组与映射表（如库存目标、加工策略、基建方案映射）在下层整表替换。
- 原生 MaaCore 参数通过 `[core.<TaskType>]` / `[schemes.core.<TaskType>]` 在最终提交前覆盖同名字段。

```toml
# profiles/alpha.toml
name = "alpha"
enabled = true

[inventory.materials]
T3 = 200

[[schemes]]
id = "morning"
tasks = ["fight", "credit", "recruit", "rewards"]

[[schemes]]
id = "evening"
tasks = ["fight", "rewards"]
[schemes.core.Fight]
medicine_expire_days = 0
```

## 任务类型一览

每个方案的 `tasks` 按顺序列出待执行业务（同一方案内每种业务最多出现一次），daemon 会自动包裹 `StartUp` / `CloseDown` 生命周期：

| 业务枚举 | 行为说明 |
| --- | --- |
| `fight` | 每周剿灭（含无代理补救）、自动保全（开启 `fight.sss` 时）、按库存/效率刷理智、活动任务领奖与活动商店兑换 |
| `credit` | 好友线索访问、信用购物与按游戏日去重的助战 OF-1 |
| `recruit` | 公开招募（固定次数上限，三星保留由 Core 在游戏内判定） |
| `rewards` | 日常/周常任务、邮件与限定池每日免费单抽 |
| `infrast` | 固定排班或 243 Expert 自动换班，可选附带加工站制造 |
| `clearance` | 按需执行活动首通、剧情、突袭与复刻补三星 |
| `sss` | 按需运行本地保全派驻作业（支持按候选名单自动编队） |
| `stronghold_protocol` | 按需运行卫戍协议（刷等级奖励或刷角标） |

## 日程与单模拟器队列轮换

时间按 `Asia/Shanghai` 解析（游戏业务 04:00 换日），`weekdays` 默认 `[1,2,3,4,5,6,7]`。

- 省略 `queue` 的日程独占目标模拟器；绑定不同模拟器的日程可并行。
- 多个账号共用一台 MuMu 时，先在该实例内分别登录过各官服账号并在 WebUI 完成森空岛认证（MAA Full Auto 会从凭据派生 `StartUp.account_name` 脱敏手机号自动切号）：

```toml
[[planning.queues]]
id = "日常轮换"
accounts = ["alpha", "beta", "gamma"]
rounds = 2

[[planning.schedules]]
id = "早班"
emulator = "MuMu-1"
queue = "日常轮换"
enabled = true
times = ["04:00"]
members = [
  { account = "alpha", scheme = "日常" },
  { account = "beta", scheme = "日常" },
  { account = "gamma", scheme = "日常" },
]
```

- `rounds = 1`：按队列顺序依次跑完每个账号的整套方案。
- `rounds = 2`：先轮完所有账号的基建首轮与基建重试，再轮所有账号的其余业务与重试。换班完成后 daemon 会通过森空岛复核进驻名单，确认错配时优先安排补班。

## 加工站与九色鹿因果加工

在 `[inventory]` 中配置各档材料、技巧概要与碳块保留目标，并在 `[infrast.processing]` 下配置专职加工干员策略与九色鹿垫刀顺序：

```toml
[infrast.processing]
strategy = { "蚀清:精二" = ["T4"], "镜匠:精二" = ["T4"], "年" = ["T4", "T5"] }

[infrast.processing.nine_colored_deer]
padding_materials = ["技巧概要·卷1", "技巧概要·卷2", "碳", "碳素", "T1", "T2"]
```

- 专职干员按 `strategy` 顺序检查并受 `[inventory].materials` 水位上限约束（`0` 表示排除）；支持 `:精一` / `:精二` 精英化门槛过滤。
- 九色鹿专栏在因果 `36~39` 触发保底时不受水位上限约束，始终在未排除且原料充足的 T4 紫材料中选择当前库存最少者；垫刀消耗严格遵守 `[inventory]` 保留下限（`技巧概要·卷1` 额外保底 20，`技巧概要·卷2` 额外保底 50，目标为 `"+inf"` 的材料永不用于垫刀）。

## Expert 243 基建与搓玉

Expert 模式根据森空岛库存、制造站配方与贸易策略在四套 243 排班之间自动切换，须同时提供四份自定义排班 JSON：

| `plans` 键 | 布局（四制造、两贸易） |
| --- | --- |
| `normal` | 两赤金、两作战记录；两贸易均换龙门币 |
| `three_gold` | 三赤金、一作战记录；两贸易均换龙门币 |
| `orundum` | 两赤金、一作战记录、一源石碎片；一龙门币、一合成玉 |
| `sell_only` | 两赤金、两作战记录；一龙门币、一合成玉 |

```toml
# profiles/alpha.toml
[infrast]
plan_index = "auto"

[infrast.plans]
normal = "../infrast/alpha/two-gold.json"
three_gold = "../infrast/alpha/three-gold.json"
orundum = "../infrast/alpha/orundum.json"
sell_only = "../infrast/alpha/sell-only.json"
```

### 换产与搓玉规则

- **不会自动进入搓玉**：仅在通过 WebUI 或控制 API（`infrast.orundum.request`）显式登记进入意图后，才在下一次准备时检查仓库库存（默认龙门币 ≥ 100000，优先固源岩 > 240，其次装置 > 120）。库存不足时意图归档为 `rejected` 并移除，不会留到日后静默生效。
- **维持与切料**：已在搓玉时，将制造站待制造件数 `remain` 折算进当前材料余量（固源岩 ×2、装置 ×1）。余量不低于退出线（默认固源岩 140 / 装置 70）则维持当前配方；低于退出线且另一种材料仓库严格高于切入线时自动切料；否则退出搓玉。
- **赤金与只卖不搓**：退出搓玉时若源石碎片 > 100 进入 `sell_only`，待碎片 < 10 后回到常规模式；常规模式下赤金 < 500 切 `three_gold`，赤金 > 2000 切回 `normal`。
- 以上阈值均可在 `[infrast.inventory]` 逐字段覆写。明确选料通过补丁 Core 的原生 `originium_shard_recipe`（`Orirock` / `Device`）参数执行。

## 按需专项：推关、保全派驻与卫戍协议

- **活动首通与补三星（`clearance`）**：可单独配置 `tasks = ["clearance"]`，或与刷理智串联 `tasks = ["clearance", "fight"]`（当轮通过的关卡立即用于后续刷图选关）。复刻活动支持已完成原活动全关的账号自动重打普通关与 EX-8 突袭。
- **保全派驻（`sss` 与 `fight.sss`）**：
  - 在 `[schemes.sss]` 或上级配置 `file` 指向本地作业 JSON（相对声明它的 TOML 解析），并可选在 `[sss.tool_men]` 按职业配置开局工具人候选列表（省略时直接沿用游戏内编队；设为 `{}` 可清空继承名单）。
  - 在 `[fight]` 开启 `sss = true` 可让日常刷图自动在剿灭之后检查并补打本期保全（按赛季累计周期任务与全权委托冷却自动跳过，且同一轮内触发过实战后绝不再执行全权委托）。
- **卫戍协议（`stronghold_protocol`）**：默认 `mode = "score"` 连续刷等级奖励；可在 `[schemes.core.StrongholdProtocol]` 中切换 `mode = "badge"` 并设置 `target`（`3` 金标 / `6` 彩标）、`runs` 与 `attempts`。

## 私有认证

每个账号读取 `<auth_directory>/<name>.json`（示例见 [`examples/auth/example.json`](../examples/auth/example.json)）。推荐直接通过 WebUI「认证」表单录入手机号与密码，由一次性认证进程校验成功后以私有 ACL 与原子写入保存完整凭据。在 WebUI 中重命名或删除账号时，对应的凭据、状态、展示日志与执行档案会一并迁移或清理。
