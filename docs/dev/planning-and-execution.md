# 规划与执行引擎

## 纯规划层（`planner-planning`）

`planner-planning` 所有入口只接收调用方冻结的不可变数据，禁止隐式网络、文件、模拟器或 DLL 调用：

- **库存与观测校验**：`Inventory::observe` 校验完整 items 后才将缺失项视为 0，负数/小数/非法字段或观测缺失一律报错，不静默当零处理。
- **日常刷图（`farming`）**：
  - 优先当前开放、结束时间最早且未进入垃圾时间的活动：按 `[inventory]` 目标筛选未达标且库存最低的活动材料关；均达标时按精确十进制比较非排除关卡的搓玉效率；无效率数据时选库存最低的活动材料关。
  - 非活动或已确认垃圾时间按 `fight.priority` 依次检查当日开放的补库项：芯片（16 种直掉关，最低库存优先）、采购凭证（`AP-5`）、主线材料（`fight.material_stages`）、龙门币（`CE-6`）、技巧概要（`CA-5`），全部满足时回退 `fallback_stages`（默认 `["1-7"]`）。
  - 芯片、采购凭证和已搬空商店的活动材料将单物品缺口传给原生 `Fight.drops`，单轮达标后在同一会话内结合本轮掉落继续换关。
- **周剿灭与补救（`annihilation` / `rescue`）**：按上海时间周一 04:00 划分周界，每次从森空岛读取当周进度（不维护本地周额度投影）；活动补救期且活动结束后距周重置 ≥ 24 小时时暂缓剿灭。实时确认 `NoProxy` 且识别到唯一轮换图名称后，才向作业站检索完全自有阵容（禁止助战）的补救作业。
- **活动推关与复刻（`clearance` / `copilot`）**：
  - 结合森空岛分区非突袭计数（沿 `unlockCondition` 推导确定前缀）与 `ledger.stage` 突袭/实机回执规划待打目标；突袭不靠 EX 命名猜测，严格使用游戏表 `hardStagedId` 与战前白色/灰色六边形标记核验。
  - 作业筛选核验账号持有干员、精英化阶段与技能等级（8/9/10 级按 7 级匹配），使用二分图最大匹配选出替代干员，所有自动战斗禁止助战。
  - 复刻（`SSReopen`）面向原活动已全通账号，按冻结游戏目录逐关提交普通关（优先代理，确无代理时临时查作业）及 EX-8 突袭，本轮进度独立记录在 `ledger.reopen`。
- **活动领奖与商店（`rewards` / `shop`）**：
  - 领奖使用同 commit 游戏表任务文本作为锚点，缓存按活动窗口、视口、导航版本与素材身份隔离的按钮 ROI，未命中自动回退全屏 OCR。
  - 商店范围指纹绑定 `activity_id`、全活动 `zones/required` 与 `shop_blacklist`。收到 `EventShopResult` 的 `completed` / `unlimited_reached` 才记录 `ShopProof`。进入垃圾时间需满足同范围商店完成（普通活动另需全部推荐材料达标，复刻跳过材料检查）。
- **基建与加工（`expert` / `processing`）**：
  - Expert 243 规则见 [配置与业务指南](../configuration.md#expert-243-基建与搓玉)；进入搓玉的意图须在执行前经父 actor 事务签发 applying ACK，并在收到六房间产物回执与配方选择回执后才消费。
  - 加工站从同 commit 游戏表提取 T4/T5 配方，先专职干员后九色鹿专栏，严格遵守原料保留下限与龙门币底线，不递归合成子材料。
- **保全派驻（`sss` 与 `fight.sss`）**：支持独立 `sss` 方案与 `fight.sss = true` 自动串联（`Annihilation → SSSCopilot → Fight`）；硬约束：绝不因漏怪主动撤退重打，同一轮内只要触发过任意 `SSSCopilot` 实战绝不再执行全权委托；全权委托券不足时通过 `ledger.sss_proxy_shortage` 记入当日冷却。

## Core 能力门禁

`CoreCapabilities::from_version` 根据经 `CoreProbe` 核验的 `MaaCore.dll` 版本判定能力：含 `+patches.` 的版本（默认 `core_mode = "patched"`）启用全部补丁回调与原生参数；官方原版 Core（`core_mode = "official"`）仍支持基础日常，但在需要以下能力时会在提交前返回不可重试的 `core_patch_required:<feature>`：

- `originium_shard_recipe`：明确源石碎片配方选择（Patch 0007）
- `event_shop_structured_result`：活动商店结构化购买与空黑名单支持（Patch 0005）
- `fight_structured_callbacks`：跟踪碎石消耗与结构化 `FightStopped`（Patch 0006）
- `sidestory_reopen_batch`：原生 `SSReopen-*` 批处理（Patch 0004）
- `copilot_auto_restart`：Copilot 漏怪自动重启与 `CopilotBattleResult`（Patch 0008）
- `sss_native_formation`：保全派驻原生 20 人编队（Patch 0009）

## 执行器与回调归约（`planner-execution`）

- **单会话动态执行**：`DynamicSession` 整轮只连接一次游戏与 MuMu，阶段间在空闲会话追加任务并按需加载私有覆盖层，保留同一句柄与编队；检测到掉线或全局错误立即停止，销毁会话绝不操作模拟器。
- **终态围栏与可信证据**：Core 工作线程与回调线程异步分离，`AsstRunning = false` 不代表回调送达；执行器按实际 `task_id` 与任务类型注册终态 fence 等待匹配回调（10000/10002/10004），绝不以固定 `sleep` 替代。
- **账本证据绑定**：回调从持久化 `callbacks.jsonl` 归约出 `BusinessResult` 与 `LedgerEvent`；只有携带绑定日志行号的有效证据才允许由 `planner-daemon` 写入 SQLite 账本。任务链正常结束本身不等于通关、领取、加工或购物完成。
