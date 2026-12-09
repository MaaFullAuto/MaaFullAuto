# 自定义 Core 节点与模板清单

本清单列出 MAA Full Auto 内置及按业务生成的节点。表中标明各节点复用的 Core 基础任务。运行时节点
数量随计划、配方、活动和图片变体而变化，因此用名称模式列出，不能给出固定总数。
节点按业务分组写入覆盖层的 `resource/tasks/*.json`。

## 总体分组和名称规则

`P@Name` 表示对应前缀 P 下的完整节点键。N/i 是本次计划中的索引，不是账号 ID、
关卡编号或持久通关记录；h 是目标 stage ID 与关卡代码摘要的前 12 位。

| 实际运行时前缀 P | 用途 | 后缀来源 |
| --- | --- | --- |
| `Planner@Clearance{N}` | 通常按活动分区共享的通关导航 | 公共返回 + 活动地图导航 |
| `Planner@Reopen{N}` | 复刻目标导航；普通关额外检查代理指挥 | 公共返回 + 活动地图导航 + 复刻选关 |
| `Planner@Story{N}` | 尾部剧情关导航和跳过剧情 | 公共返回 + 活动地图导航 + 剧情 |
| `Planner@RaidProbe{N}` | 没有兼容作业时仍保留的突袭探测目标导航 | 公共返回 + 活动地图导航 |
| `Planner@Raid{h}` | 选中目标关后检查突袭历史完成标记 | 突袭探测 |
| `Planner@Shop{N}` | 活动商店导航 | 公共返回 + 商店导航 |
| `Planner@Rewards{N}` | 活动任务领奖 | 公共返回 + 领奖导航/领取 |
| `Planner@Processing{N}` | 加工站操作 | 加工站基础图及每个配方的四个节点 |
| `Planner@Rescue` | 剿灭无代理记录时的补救和战后核验 | 剿灭补救 |
| `Planner@GameResources` | 游戏客户端资源更新就绪检查 | 维护检查 |

`Planner@StoryTemplate`、`Planner@ProcessingTemplate` 是源码中用于实例化的占位前缀，
不会以该占位名提交实际业务任务。源码中的 `Planner@Raid@…` 也会替换为含 h 的前缀。
`Planner@TutorialStop` 只是缺少教程作业时的计划标记，没有对应加载节点，也不会调用它。
`task-templates.json` 是官方基节点到图片的引用映射，不是另一批自定义节点。

以下相同后缀在不同 P 下是不同节点；例如地图 Locked 执行 Stop，而领奖 Locked
仅报告页面状态。节点未写 action 时按显式基任务/Core 默认值执行，不能一概理解为
只观察。本清单解释业务含义，不代替完整图的动作与继承定义。

## 源图与运行期覆盖

规划器的源图位于 `crates/planner-planning/graphs/`。文件中的 `@节点` 引用在规划时
解析成同一私有命名空间下的完整名称。每份外置文件保留原名和必需节点，
`baseTask` 与流程引用必须指向声明的节点或该字段既有的原生 MaaCore 入口。规划器检查
1280×720 下的 ROI、固定点击和滑动坐标，再生成本页所列的 Core 覆盖层。
[源图清单](../../crates/planner-planning/graphs/README.md)

比如收据弹窗漂移时，在 `rewards.json` 调整 `Received.specificRect`，
用探针对准该入口试跑，确认 `ReceiptDismissed` 回调后发布到 `graph_overrides`。
[试跑与发布步骤](architecture.md#用-ui-探针排查界面漂移)

## 公共返回节点

适用于 Clearance、Reopen、Story、RaidProbe、Shop、Rewards。Processing 内嵌同义的
六个返回节点，但没有 FromAnnihilation；具体后续连线由所属流程控制。

| 节点后缀 | 名称语义与实际用途 |
| --- | --- |
| `Home` | 识别已在游戏主界面；领奖流程会接着进入终端。 |
| `FromAnnihilation` | 识别并离开剿灭专用返回界面，再尝试回到主界面。 |
| `Back` | 点击返回，逐层退出当前页面。 |
| `RecoverDefeat` | 处理战斗失败页面，以便重新导航。 |
| `RecoverSettlement` | 识别仍停留的战斗结算页面。 |
| `DismissSettlement` | 点击角落退出结算，再继续回主界面。 |
| `ToHome` | 返回主界面的流程入口，在上述候选状态之间导航。 |


## 活动地图导航

完整应用于 Clearance、Reopen、Story、RaidProbe。Terminal、TerminalReady 和
BackToActivity 也用于 Shop/Rewards，但其返回目标由该流程定义。

| 节点后缀 | 名称语义与实际用途 |
| --- | --- |
| `Terminal` | 从主界面进入终端。 |
| `TerminalReady` | 确认终端界面已出现。 |
| `BackToActivity` | 退出错误子页或当前分区，重新尝试本流程的目标页面/入口。 |
| `Activity` | 使用 Core 活动总入口，依次尝试 `SS-OpenOcr` 和 `SS-Open`。 |
| `Area` | 进入分区时的入口，依次尝试已在地图、分区按钮和锁定状态。 |
| `Map` | 通过本区关卡代码 OCR 确认已在目标分区地图。 |
| `SwitchArea` | 已知当前分区时切区。依次检查目标地图、目标分区按钮，两者都未识别时点一次返回并重新检查。 |
| `Region` | 继承 Core 的 `SS-OpenOcr`，传入目标区名并把搜索框扩到全屏，点击普通／EX／S 入口。 |
| `Locked` | 识别尚未解锁、尚未开放等提示；地图导航中执行 Stop。 |
| `NonPerfect` | 官方 Core 基础 Copilot 使用此节点识别二星结算。补丁 Core 直接提供结算星级。 |

MAA Full Auto 给 `Region` 传入官服游戏表的 `zoneNameSecond`，沿用官方节点的中文 OCR、点击和等待动画。`Map` 复用 `ClickStageName`，用目标分区的关号确认地图。`BackToActivity` 复用 `Return`。MAA Full Auto 定义这些节点的执行顺序，以及识别到未解锁提示时的停止条件。普通／EX／S 切区无需制备图片。[官方 OCR 基础节点](https://github.com/MaaAssistantArknights/MaaAssistantArknights/blob/v6.23.1/resource/tasks/Stages/base.json#L2-L9) · [分区与关卡识别](../../crates/planner-planning/src/clearance.rs) · [返回路径](../../crates/planner-planning/src/private_graph.rs)

若新版面无法识别区名，重试后仍无法确认地图，执行器以 `navigation_failed` 停下本轮推关。适配这种入口时，优先组合能到达该分区的官方任务。若上游只提供适用的图片，则由 MAA Full Auto 编排任务并直接引用该官方模板。前两种方式都无法覆盖实机样本时，再考虑从游戏包制备专图。当前自动制备的活动模板用于领奖和商店。[执行与重试](../../crates/planner-execution/src/clearance.rs) · [现有素材制备](../../crates/planner-assets/src/navigation.rs)

同一轮推关内，执行器记住已确认的 `zoneId`。换区时先提交 MAA Full Auto 生成的 `Custom(SwitchArea)`，让 Core 从当前画面找入口；首次定位或切换失败时，再从游戏主界面经终端重新进入活动。[切区任务定义](../../crates/planner-planning/src/private_graph.rs) · [执行器导航顺序](../../crates/planner-execution/src/clearance.rs)

### MaaCore 的活动导航覆盖范围

逐个检查以下正式版官服 `resource/tasks/Stages` 中的活动配置，排除公共规则 `base.json` 和物资筹备 `Supplies.json`。普通关一列只计名为「活动文件前缀-数字」的顶层任务。每个版本单独计数，同一活动可出现在多个版本中。[v6.10.0 资源](https://github.com/MaaAssistantArknights/MaaAssistantArknights/tree/v6.10.0/resource/tasks/Stages) · [v6.18.0 资源](https://github.com/MaaAssistantArknights/MaaAssistantArknights/tree/v6.18.0/resource/tasks/Stages) · [v6.23.1 资源](https://github.com/MaaAssistantArknights/MaaAssistantArknights/tree/v6.23.1/resource/tasks/Stages)

| MaaCore | 活动配置 | 普通关同名入口 | EX 或 S 关卡同名入口 |
| --- | ---: | ---: | ---: |
| 6.10.0 | 41 | 140 | 0 |
| 6.18.0 | 44 | 151 | 0 |
| 6.23.1 | 46 | 159 | 0 |

三个版本都有终端活动总入口 `SS-OpenOcr`、`SS-Open`，后者引用 `StageSideStory.png` 和 `StageActivity.png`。三个版本也都有图内选关节点 `StageNavigationBegin`、`ClickStageName` 和 `ClickedCorrectStage`。每份活动配置至少提供了一个普通关入口。v6.23.1 的 `template/StageNavigation/SideStory` 下只有 10 个活动专用子目录。[上游通用入口](https://github.com/MaaAssistantArknights/MaaAssistantArknights/blob/v6.23.1/resource/tasks/Stages/base.json#L2-L17) · [图内选关节点](https://github.com/MaaAssistantArknights/MaaAssistantArknights/blob/v6.23.1/resource/tasks/tasks.json#L240-L319) · [导航模板目录](https://github.com/MaaAssistantArknights/MaaAssistantArknights/tree/v6.23.1/resource/template/StageNavigation/SideStory)

OS 用 OCR 点普通区「圣巡之旅」。TL 在终端识别活动时，候选文字包括 EX 区「长冬初青」和 S 区「世纪之春」。匹配到任一名称，下一步都交给 `TLChapterToTL` 用两张专图进普通区。SL 的活动规则只导航到「温泉假日」，文件中没有 EX 区「城市寻宝」、S 区「岩浆冲浪」的文字。因此活动任务里的 OCR 候选词也不能充当完整的分区表。[OS](https://github.com/MaaAssistantArknights/MaaAssistantArknights/blob/v6.23.1/resource/tasks/Stages/OS.json) · [TL](https://github.com/MaaAssistantArknights/MaaAssistantArknights/blob/v6.23.1/resource/tasks/Stages/TL.json) · [SL](https://github.com/MaaAssistantArknights/MaaAssistantArknights/blob/v6.23.1/resource/tasks/Stages/SL.json) · [官服分区表](https://github.com/ArknightsAssets/ArknightsGamedata/blob/4cf0cdfdfa28e2b30c0c7c87b271073fcb7ec062/cn/gamedata/excel/zone_table.json)

`Fight(stage)` 先查找同名任务，缺少时只尝试解析主线关号。上游集成文档给出的当期 SS 导航范围是普通刷图关，以 `StageActivityV2.json` 的列表为准。2026-11-25 使用实际 v6.23.1 DLL 和本机官服资源、热更新做离线参数验证。调用 `AsstAppendTask` 提交 `Fight` 时，`OS-9`、`TL-8`、`SL-8`、`TD-8` 均返回有效任务 ID。`OS-EX-8`、`TL-EX-1`、`TL-S-1`、`SL-S-1`、`TD-S-1` 均返回 0。此检查只验证任务能否入队。[Fight 集成文档](https://github.com/MaaAssistantArknights/MaaAssistantArknights/blob/v6.23.1/docs/zh-cn/protocol/integration.md#L146-L160) · [原生关号解析](https://github.com/MaaAssistantArknights/MaaAssistantArknights/blob/v6.23.1/src/MaaCore/Task/Fight/StageNavigationTask.cpp#L41-L72)

进到目标分区地图后，原生多作业 `Copilot` 可用关卡专图或 OCR 滑图、点关并核对关号。上游要求一组作业位于同一张可滑动的地图上。MAA 的 `Arknights-Tile-Pos` 提供战斗地块，例如 `TL-S-1` 的部署地图。官服游戏表里的 `TD-EX-1` 和 `TD-S-1` 同属「踏破泡影」，两关之间可留在同一分区继续选关。[Core 多作业说明](https://github.com/MaaAssistantArknights/MaaAssistantArknights/blob/v6.23.1/docs/zh-cn/manual/introduction/copilot.md#L31-L36) · [选关实现](https://github.com/MaaAssistantArknights/MaaAssistantArknights/blob/v6.23.1/src/MaaCore/Task/Miscellaneous/MultiCopilotTaskPlugin.cpp#L76-L168) · [TL-S-1 战斗地块](https://github.com/MaaAssistantArknights/MaaAssistantArknights/blob/v6.23.1/resource/Arknights-Tile-Pos/act55side_s01-activities-act55side-level_act55side_sub-1-1.json) · [官服关卡表](https://github.com/ArknightsAssets/ArknightsGamedata/blob/4cf0cdfdfa28e2b30c0c7c87b271073fcb7ec062/cn/gamedata/excel/stage_table.json)

## SideStory 商店导航

活动相关资源统一称为 sidestory，覆盖活动总入口、普通/EX/S 分区、剧情、领奖与
商店。这里的分组不限于购买；建议资源文件叫 `sidestory.json`，而不是
`activity-shop.json`。当前实现模块仍叫 shop/rewards/clearance，不因此改变业务字段。

Shop 使用公共返回七节点，以及 Terminal、TerminalReady、BackToActivity；另外有：

| 节点后缀 | 名称语义与实际用途 |
| --- | --- |
| `Open` | 复用 Core 的 `SS-OpenOcr`（活动名称与别名）和 `SS-Open`（Core 模板）进入活动主界面，再用活动专用模板进入任务页或商店。 |
| `FromActivity` | 已在活动内时的恢复入口，检查目标页，否则点入口或返回活动页。 |
| `Entry` | 第一个入口模板变体；商店使用 shop 角色，领奖使用 missions 角色。 |
| `Entry{i}` | 后续入口模板变体，i 从 1 开始；是候选样式/缩放，不是关卡编号。 |
| `ShopReady` | 用商店横幅裁剪生成的模板确认已进入正确商店。领奖流程会移除此节点。 |


点击商店入口后，购买交给 Core 的 `Custom` / `SS@Store@Begin` 原生购买能力，
并传入活动商店黑名单。`SS@Store@Begin` 不是我们新定义的 MAA Full Auto 节点，不在此
展开 Core 内部的全部购买节点。

## SideStory 活动任务领奖

Rewards 使用公共返回节点，以及 Terminal、TerminalReady、BackToActivity、Open、
FromActivity 和 Entry / Entry{i}；移除商店专用 ShopReady。再增加以下节点，
其中 CachedControls / CachedClaim 仅在存在有效 ROI 缓存时生成。

| 节点后缀 | 名称语义与实际用途 |
| --- | --- |
| `MissionReady` | 根据游戏数据中的活动任务文案 OCR 确认领奖页面。 |
| `MissionControls` | 在全屏搜索一键领取控件，保留 OCR/位置证据。 |
| `Claim` | 在全屏识别并点击一键领取。 |
| `WaitReceipt` | 点击后等待物资弹层或干员跳过按钮，最多复查四次。 |
| `OperatorSkip` / `OperatorAdvance` | 复用免费单抽的跳过模板和动画续点动作。识别到跳过按钮后才允许续点。 |
| `ReturnedToMissions` / `WaitAfterReturn` | 干员揭晓后短暂返回任务页时，继续等候收据。超过次数后转入 NoReceipt。 |
| `Received` | 识别获得物资弹层，点击 `[620,625,40,35]`，等待 1200 毫秒，再尝试 `Received` 或 `ReceiptDismissed`，最多点击 10 次。 |
| `ReceiptDismissed` | 已离开获得物资弹层后的结束节点。 |
| `NoClaim` | 没有匹配到可领取按钮的兜底终点；不等同于本次领取成功。 |
| `NoReceipt` | 点击后没有确认到领取回执的兜底终点。 |
| `Locked` | 领奖页面内识别尚未开放或尚未解锁，不执行地图导航的 Stop 动作。 |
| `Incomplete` | 领奖页面内识别未完成或尚未达成。 |
| `CachedControls` | 存在有效 ROI 缓存时，先在局部区域寻找领取控件。 |
| `CachedClaim` | 在缓存 ROI 内点击领取；识别失败仍有全屏路径。 |


领奖入口图由素材准备层生成。MissionReady 与领取按钮通过 OCR 判断，识别文字、
点击动作和重试顺序由图资产提供。[领奖节点](../../crates/planner-planning/graphs/rewards.json) ·
[领奖导航](../../crates/planner-planning/graphs/reward-navigation.json)

## 复刻普通关的目标绑定与代理观察

Reopen 的滑动、找关和代理启用循环复用 Core。入口为隐式派生的
`P@StageNavigationBegin`。
本项目仅向下面四个节点绑定目标或观察无法代理状态：

| 节点后缀 | 名称语义与实际用途 |
| --- | --- |
| `ClickStageName` | 为官方 OCR 选关图绑定本次关卡代码 |
| `ClickedCorrectStage` | 确认目标后，检查已启用代理、无法代理或调用官方 StageQueue@CheckPrts |
| `NoProxy` | 观察一种无法代理状态，结束后决定是否请求作业 |
| `NoProxyAlt` | 观察另一种无法代理状态 |

## 剧情关节点

Story 在公共返回、地图导航基础上额外生成以下七个节点。

| 节点后缀 | 名称语义与实际用途 |
| --- | --- |
| `PlotBegin` | 剧情关流程入口；先检查选关面板，否则开始地图复位。 |
| `PlotRight` | 使用官方 FullStageNavigation 进行有界地图复位。 |
| `PlotSeek` | 寻找剧情关入口，找不到则继续滑动。 |
| `PlotLeft` | 沿地图另一方向滑动，回到 PlotSeek。 |
| `PlotClick` | OCR 点击目标剧情关代码。 |
| `PlotPanel` | 确认剧情关，子流程直接调用官方 BattleStartPlot 完整跳剧情链。 |
| `PlotReturned` | 确认重新看见目标关代码，作为返回地图的终点。 |


剧情节点维护在规划资产中。[story.json](../../crates/planner-planning/graphs/story.json)

## 突袭历史完成探测

以下七个节点属于 `Planner@Raid{h}`。它不与 `Planner@RaidProbe{N}` 混为一谈：
RaidProbe 是计划中地图导航的前缀，Raid{h} 是战前选关与标记探测的独立 Custom 图。

| 节点后缀 | 名称语义与实际用途 |
| --- | --- |
| `Begin` | 战前突袭完成状态探测入口。 |
| `ClosePanel` | 发现其他选关面板时关闭面板，再寻找目标关。 |
| `ClickStageName` | 为官方 StageNavigationBegin 找关图绑定目标代码。 |
| `ClickedCorrectStage` | 确认正确关卡后检查白色/灰色标记。 |
| `Completed` | Core RGBCount 匹配白色完成标记：登记突袭已完成并跳过。 |
| `Incomplete` | Core RGBCount 匹配灰色标记：明确未完成，才允许继续作战。 |
| `Unknown` | 白色、灰色都未匹配的兜底；不授权战斗，也不登记完成。 |


来源：[raid-completion.json](../../crates/planner-execution/assets/raid-completion.json)、
[raid.rs](../../crates/planner-execution/src/raid.rs)。

## 剿灭全权委托与补救核验

普通剿灭使用原生 `Fight(stage="Annihilation")`。
仓库仍有固定的 Rescue 补充图：仅在确认无法代理并选出补救作业后，通过 Copilot
战斗，再核验结算、启用全权委托和关卡身份。这些规则并非从游戏图片自动制备。
基础 JSON 有十三节点，Rust 额外注入 Stage0，共十四节点。

| 节点后缀 | 名称语义与实际用途 |
| --- | --- |
| `Stage0` | OCR 确认当前剿灭关名称；0 是固定节点后缀，不代表剿灭第零关。 |
| `Uncertain` | 核验证据不足的兜底终点。 |
| `OrdinaryProxy` | 识别普通代理已启用，用于与全权委托选中状态区分。 |
| `Activate` | 尝试启用剿灭全权委托，再检查启用结果。 |
| `Record` | 处理剿灭代理记录确认界面，继续等待结算。 |
| `Wait` | 补救 Copilot 后的核验入口，轮询失败、记录、升级和结算页面。 |
| `Dismiss` | 退出结算，再核验委托是否可以启用。 |
| `NoProxy` | 识别剿灭无法代理的状态。 |
| `Ready` | 确认剿灭全权委托已启用；不是“已执行完一次剿灭”的证明。 |
| `Unavailable` | 有界尝试后未能启用委托的兜底终点。 |
| `Settled` | 处理剿灭专用结算页面。 |
| `LevelUp` | 处理升级弹层，再继续核验结算。 |
| `SettledGeneric` | 处理通用结算页面，补充专用结算识别。 |
| `Defeat` | 识别补救战斗失败，终止核验。 |


补救图复用 Core 官方资源中的按钮及结算图片。
[rescue.json](../../crates/planner-planning/graphs/rescue.json) · [执行核验](../../crates/planner-execution/src/rescue.rs)

## 加工站节点

Processing 先包含公共返回表中的 Home、Back、RecoverDefeat、RecoverSettlement、
DismissSettlement、ToHome。下表列出其余基础节点及按配方生成的节点。

| 节点后缀 | 名称语义与实际用途 |
| --- | --- |
| `EnterBase` | 将流程交给官方 InfrastBegin，进入基建。 |
| `Open` | 加工站入口候选选择，尝试标准/迷你布局。 |
| `Facility` | 点击标准布局中的加工站。 |
| `FacilityMini` | 点击迷你布局中的加工站。 |
| `RoomWorkbench` | 在房间内识别「设施信息」，点击左下角的加工入口。 |
| `Workshop` | 确认已经进入加工台。 |
| `LowMood` | 识别超负荷加工提示。 |
| `Locked` | 识别配方尚未解锁。 |
| `Unavailable` | 识别材料、原料或龙门币不足。 |
| `NoOperator` | 识别未安排加工干员。 |
| `Increase` | 增加加工数量。 |
| `Decrease` | 减少加工数量。 |
| `Quantity` | OCR 读取当前加工数量。 |
| `Start` | 点击开始加工，然后等待获得物品。 |
| `Obtain` | 处理获得物品提示，再确认回到加工站。 |
| `Probe` | 加工前检查心情、干员、材料和加工站页面状态。 |
| `RecipeList` | 确认加工台，点击中央产物格打开配方列表。 |
| `EliteMaterials` | 选择左侧的「精英材料」分类。 |
| `Scroll` | 向下浏览配方列表。 |
| `Top` | 反向滑动，将配方列表复位至顶部。 |
| `FindRecipe{i}` | 在当前页找配方，找不到时向下滚动。 |
| `Recipe{i}` | OCR 点击第 i 个目标配方。 |
| `Material{i}`、`MaterialName{i}` | 继承官方 `MiniGame@MaterialSynthesis@Material`，填入目标图标，再核对下方的完整材料名。 |


加工站图由公共节点和按配方实例化的节点组成。
[processing.json](../../crates/planner-planning/graphs/processing.json) ·
[processing-recipe.json](../../crates/planner-planning/graphs/processing-recipe.json)

## 源石碎片明确配方

补丁 Core 的原生 Infrast 接收 `originium_shard_recipe`（`Orirock` 或
`Device`），按制造站执行选料与确认并发出 `OriginiumShardRecipeSelected`
或 `OriginiumShardRecipeFailed`。私有覆盖层的所有节点使用 `Planner@` 命名空间。
[Expert 基建](../configuration.md#expert-243-基建与搓玉)

## 游戏资源就绪维护节点

这里的 GameResources 指游戏客户端内容下载，不是 MaaCore 的模板资源更新。

| 节点后缀 | 名称语义与实际用途 |
| --- | --- |
| `Check` | 游戏资源就绪检查入口：黄色 START、下载提示、等待。 |
| `Ready` | 识别黄色 START 按钮；不点击，不证明游戏已经登录。 |
| `Wait` | 按维护轮询间隔等待后重新 Check。 |
| `DownloadPrompt` | 识别游戏客户端资源下载或更新提示。 |
| `ConfirmDownload` | 点击确认/开始下载，再等待资源就绪。 |


来源：[maintenance.rs](../../crates/planner-daemon/src/maintenance.rs)。

## 自定义节点与直接复用的原生能力

StartUp、Fight、Copilot、Mall、Recruit、Award、Infrast 等是 API 任务类型；
不因 MAA Full Auto 调用了它们，就要在我们的任务文件中复制同名图。实际普通剿灭用
Fight，日常领奖用 Award，活动任务领奖才是上述 Rewards 自定义图。源代码中对
Home、Fight、GoTerminalStopflag、SS-OpenOcr、ClickStageName、各种结算基任务以及
SS@Store@Begin 的引用，是复用 Core 能力，不是我们拥有的另一套实现。

## template 中实际有哪些资源

| 内容 | 当前识别/生成方式 | 当前模板名或引用关系 |
| --- | --- | --- |
| 突袭完成/未完成标记 | 两张人工选取的真实 Core 截图局部，随程序内嵌 | `custom-maa-planner/custom-maa-planner-raid-{completed,incomplete}.png` |
| 活动商店入口 | 从 bg_shop / bg_shop_02 / btn_shop_text 源素材生成多种缩放及掩码 | `custom-maa-planner/custom-maa-planner-nav-{h24}.png`，由 entries.shop 指定角色 |
| 活动领奖入口 | 从 bg_mission / bg_mission_02 / btn_mission_text 源素材生成多种缩放及掩码 | 同类内容摘要名，由 entries.missions 指定角色 |
| 商店页面确认标志 | 从活动商店横幅裁剪高方差细节并生成缩放变体 | 同类内容摘要名，由 shop_ready 指定角色 |
| 加工产物核验模板 | 从固定 Core 快照的 template/items 图标按 1.2 倍缩放 | `custom-maa-planner/custom-maa-planner-processing-material-{item_id}.png` |
| 返回、终端、结算、剧情和委托通用标志 | 直接引用官方模板 | 保持官方名称，不复制改名成我们的素材 |

这里 h24 是 PNG 内容 SHA256 的前 24 个十六进制字符，完整摘要仍随冻结清单保存。
相同图片可以被不同角色复用，图片名不必承载全部活动、角色、缩放和来源信息。
名称冲突但内容不一致会拒绝生成。源码与来源映射见
[navigation.rs](../../crates/planner-assets/src/navigation.rs)。

以下入口使用文字识别或 Core 选关：

| 目标 | 当前路径 |
| --- | --- |
| 活动总入口 | Activity / Open 按活动名和别名 OCR，也可匹配 Core 的通用入口图 |
| 普通、EX、S 分区入口 | Region 按目录中的分区名 OCR，Map 用关卡代码 OCR 确认 |
| 具体普通/EX/S 战斗关 | Core Copilot 选关；复刻普通关和突袭检查复用 StageNavigationBegin，并绑定 ClickStageName／ClickedCorrectStage |
| 剧情关入口 | PlotClick / PlotPanel 根据剧情关代码 OCR |
| 领奖页确认 | MissionReady 根据游戏目录文案 OCR |
| 一键领取按钮 | MissionControls / Claim 识别“一键领取”或“键领取”。已有有效缓存时优先局部识别，未命中再全屏查找。[缓存来源与键](runtime-and-maintenance.md#游戏维护素材导出与缓存清理) |

## 覆盖层文件布局

导出器按节点用途分组，只写出本次需要的文件：

```text
覆盖层/resource/
├── tasks/
│   ├── common.json
│   ├── annihilation.json
│   ├── sidestory.json
│   ├── raid.json
│   ├── processing.json
│   ├── game-resources.json
│   └── custom.json
└── template/
    └── custom-maa-planner/
        ├── custom-maa-planner-raid-completed.png
        ├── custom-maa-planner-raid-incomplete.png
        ├── custom-maa-planner-nav-<h24>.png
        └── custom-maa-planner-processing-material-<item_id>.png
```

- common 表达公共返回/导航规则，仍需按所属流程实例化；不能只抽走前缀便共享连线。
- annihilation 放我们的 Rescue 补充规则，普通剿灭仍用原生 Fight。
- sidestory 汇集活动地图、普通/EX/S 分区导航、复刻代理探测、剧情、领奖与商店，
  包含固定规则和由本次活动数据/入口模板实例化的节点。
- raid 放通用战前突袭完成标记检查；processing 与 game-resources 放各自独立流程。
- 动态生成不等于不在 tasks 文件中：图片制备后，节点引用它们的路径并一起进入覆盖层。

其他节点写入 custom.json。模板使用专用目录和文件名前缀，以便 Core 按路径后缀查找时区分同名图片。

三条导出路径（整份计划、动态阶段、游戏资源就绪维护）均写 `resource/tasks/*.json`，
按上述职责分组；无节点的覆盖层写空的 `custom.json`。节点名、跨文件连线、业务索引及
回调不变。所有文件纳入冻结清单的哈希校验；旧冻结计划的 `tasks.json` 仍按原路径加载。
总体架构见 [architecture.md](architecture.md)。
