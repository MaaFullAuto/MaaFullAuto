# 配置字段参考

配置解析和日程编译见 [workspace.rs](../crates/planner-core/src/config/workspace.rs) 和 [planning.rs](../crates/planner-core/src/config/workspace/planning.rs)。字段校验和选关、加工实现见
[`config.rs`](../crates/planner-core/src/config.rs)、[`catalog.rs`](../crates/planner-planning/src/catalog.rs)、
[`farming.rs`](../crates/planner-planning/src/farming.rs)、[`processing.rs`](../crates/planner-planning/src/processing.rs)。
信用商店与公招的 Core 默认值按 v6.23.1 核对，MAA Full Auto 自选值以安装模板为准。[MallTask](https://github.com/MaaAssistantArknights/MaaAssistantArknights/blob/v6.23.1/src/MaaCore/Task/Interface/MallTask.cpp) · [RecruitTask](https://github.com/MaaAssistantArknights/MaaAssistantArknights/blob/v6.23.1/src/MaaCore/Task/Interface/RecruitTask.cpp)

## 文件和类型约定

- `config.toml` 保存 daemon 设置、共享策略默认值、`[[planning.schedules]]` 日程和 `[[planning.queues]]` 队列。
- `profiles/<name>.toml` 保存账号身份、默认策略及 `[[schemes]]` 任务方案。每个方案包含可读的 id、业务顺序 tasks 及策略覆盖。
- 业务表中的安装值来自首次初始化写入的根层模板。账号和方案可以逐项继承。根层须提供完整的 `[fight]`、`[sidestory]` 和 `[credit]` 业务策略。下文字段表列出安装模板的取值，账号和方案只需填写覆盖项。启用 expert 基建时，合并后的策略还需要完整的库存阈值。[安装模板](../example.toml)
- `u32` 为 0…4294967295；`u64` 为非负整数，但 TOML 整数语法上限为有符号 64 位最大值。
- `路径` 为非空字符串；daemon 路径相对于 config.toml；基建路径相对于**声明它的文件**。
  账号和方案的基建路径都相对于该 profile 文件所在的 profiles 目录。
  支持 `~`、`~/`、`~\` 展开；Windows daemon 解释的是 Windows 路径。
- `映射<K,V>` 为 TOML table / inline table；动态键需要中文时加引号。
- `?` 代表可省略，不表示支持 `null`；TOML 没有 null。
- MAA Full Auto 校验自己的字段名和业务名，包括关闭的账号和排期。`core` 表内的原生参数名由 MaaCore 解释。
- 认证密钥在 `auth/<name>.json`，基建原生方案是另一个 JSON 协议；它们不属于本 schema。

## 日程与队列字段

| 对象 | 字段 | 含义 |
| --- | --- | --- |
| `planning.schedules` | `id`、`emulator` | 日程名称、本次运行的 MuMu 名称 |
| | `enabled?`、`times?`、`weekdays?` | 定时默认关闭。启用时填写至少一个 HH:MM，星期默认 1–7 |
| | `queue?` | 省略表示单账号独占，否则填写队列 id |
| | `members?` | 包含 `account`、`scheme` 的数组。同一关联只出现一次，同一账号内按方案排列顺序执行 |
| `planning.queues` | `id`、`accounts?` | 队列名称、跨日程复用的账号顺序。日程新关联的账号默认追加到末尾 |
| | `rounds?` | 默认 2，逐账号轮完基建再轮其余业务。设为 1 时每个成员连续执行整套方案 |

日程和队列的 `id` 是 WebUI 上看到的名称。日程名在日程中唯一，队列名在队列中唯一，两者都要求安全文件名且首尾无空白。方案名在所属账号内唯一。手工改名时同步修改引用，WebUI 会随改名更新引用并迁移日程上次触发时间。

## 继承和合并

执行策略的优先级为 `账号方案 > 账号 > config.toml 根表`。加载直接校验配置。已接纳的任务使用接纳时冻结的策略，重试仍使用同一份参数。

| 值种类 | 当前合并规则 |
| --- | --- |
| 未写字段 | 继承上层 |
| 标量，包括 false 和 0 | 覆盖上层；随后仍须通过字段校验 |
| 数组 | 整个替换，不追加、不去重；空数组是否有效取决于字段 |
| 业务 table | 按字段递归合并；同名标量覆盖 |
| 目标、方案、加工策略与主线材料映射 | 整个替换；包括 `inventory.chips`、`fight.material_stages`、`infrast.plans`、`infrast.processing.strategy`；`inventory.materials` 支持按单键递归覆盖 |
| 空映射 `{}` | 清空上述字典；普通业务 table 的 `{}` 仍表示不覆盖其中的字段 |
| 自动 OCR | daemon 的 `ocr={backend="auto"}` 跟随 Core 默认；不存在账号/排期覆盖 |

合并由 `workspace::merge_policy` 实现：业务 table 递归合并，列表和标量直接替换；目标/方案/加工筛选字典按字段名明确指定为整表替换。
执行环境字段只存在于 daemon 类型中；profile/schedule 使用严格的 `deny_unknown_fields`，写入这些字段直接报错，不是“写了但忽略”。
没有 `append`、`+=` 或列表拼接协议；需要“再加一项”时，在下层写出最终完整列表。

身份字段和触发字段不参与继承。账号的 enabled 和全局日程的 enabled 分别控制该账号是否参与执行、该日程是否按时启动。
解析时会校验 daemon、合并后的账号、合并后的方案，不只是校验最终实际启用的排期。
部分业务校验只在生成对应业务任务后发生，不能把“配置被接纳”等同于“所有资源已可用”。

## 仅 daemon：config.toml

| 字段 | 类型 | 默认 | 当前含义与限制 |
| --- | --- | --- | --- |
| `web_host` | IPv4 字符串 | `"127.0.0.1"` | WebUI 监听地址，`"0.0.0.0"` 监听所有 IPv4 网卡 |
| `web_port` | u16 | 8765 | WebUI 监听端口，0 由 Windows 分配，修改后重启 daemon |
| `web_trust_loopback_proxy` | bool | false | 信任由本机回环连接转入的 WebUI 请求，由反向代理管理访问，重启后生效 |
| `core_mode` | enum<string> | `"patched"` | 受管 `MaaCore.dll` 更新源：`patched`（默认，自动跟踪 `MaaFullAuto/MaaCore-Patches` 最新 Release）或 `official`（自动跟踪官方 `MaaAssistantArknights` 最新 Release）。`patched` 模式未设 `advanced.resource_directory` 时仍会自动准备官方基础资源与热更新 |
| `mumu` | 路径? | 自动发现 | MuMu 安装根；无法唯一发现时需要指定，不是模拟器实例名 |
| `runtime_directory` | 路径 | `runtimes` | 受管 Core、资源快照及相关缓存根目录 |
| `auth_directory` | 路径 | `auth` | 认证 JSON 根目录 |
| `maintenance` | bool | false | 开启自动每日游戏/APK 维护 |
| `maintenance_time` | string | `"11:00"` | 上海时间，严格 HH:MM；maintenance=false 时仍校验格式 |
| `cleanup` | bool | 模板 false，省略时 true | 自动清理受管的可重建缓存 |
| `cache` | table | 以下默认值 | 缓存保留策略容器 |
| `cache.apk_days` | u32 | 1 | APK 类缓存保留天数，范围 1…3650 |
| `cache.download_days` | u32 | 3 | 下载类缓存保留天数，范围 1…3650 |
| `cache.cache_days` | u32 | 3 | 其他受管缓存保留天数，范围 1…3650 |
| `cache.core_keep` | u32 | 1 | Core 快照保留数量，范围 1…100。运行中和待恢复任务的资源仍受保护。 |
| `advanced` | table | 空 | 本地工具/资源覆盖容器 |
| `advanced.resource_directory` | 路径? | 受管资源 | 显式资源目录覆盖 |
| `advanced.adb` | 路径? | MuMu 自带 ADB | ADB 可执行文件覆盖，默认 `<mumu>/nx_main/adb.exe` |
| `advanced.graph_overrides` | 绝对目录路径? | 内置任务图 | 规划时读取目录中的同名 JSON。缺文件时采用内置版本。文件无效时当前准备失败并报告原因 |
| `execution_timeout` | u32 | 7200 | 秒，必须 >0；传入执行 worker 的执行期限；不应理解为包含全部前置网络/资源准备的全流程总时限 |
| `touch_mode` | string | `"MiniTouch"` | 仅 MiniTouch / MaaTouch / ADB，校验忽略大小写；下发 Core 时转小写 |
| `ocr` | table? | `{backend="auto"}` | 跟随 Core 默认或明确指定后端 |
| `ocr.backend` | enum<string> | 有 ocr 时必填 | 仅 `auto` / `cpu` / `gpu`；auto 不下发静态选项，cpu 仅下发 CPU，gpu 仅下发 GPU |
| `ocr.instance_path` | string? | 与 description 至少填写一项 | Windows 显卡的 PnP 设备实例路径，优先匹配 |
| `ocr.description` | string? | 与 instance_path 至少填写一项 | 显卡名称，按完整名称匹配，忽略大小写 |

例如在 `config.toml` 的现有 `[advanced]` 表中加入 `graph_overrides = "D:/Planner/graph-overrides"`。
把资产清单中的文件按原文件名复制进去，例如 `rewards.json`。后续保存 JSON 后，
下一次日程准备会重新读取。移除该覆盖文件可恢复其内置版本。验证步骤见
[UI 漂移排查](dev/architecture.md#用-ui-探针排查界面漂移)。

这两个字段仅用于 `backend="gpu"`。运行 `Get-PnpDevice -PresentOnly -Class Display | Format-List FriendlyName,InstanceId` 可查看名称和实例路径。两者均填写时，实例路径优先。实例路径缺失或已变更时，只能匹配唯一同名设备。找不到显卡或同名设备有多张时，执行器会报告选卡错误。TOML 中用单引号填写 Windows 路径可保留反斜杠。

每个新执行器在加载 Core 资源前查询当次 Windows 适配器 LUID，再传给 MaaCore 6.16.1 或更新版本。设备重枚举、Windows 重启后的新任务都会重新解析。MuMu 的渲染显卡由模拟器单独选择。可分别核对 `planner-worker.exe`（部分执行路径为 `planner-executor.exe`）与 `MuMuVMMHeadless.exe` 使用的 GPU 引擎。[MAA GUI 选卡实现](https://github.com/MaaAssistantArknights/MaaAssistantArknights/blob/v6.23.1/src/MaaWpfGui/Helper/GpuOption.cs) · [Core 的 LUID 解析](https://github.com/MaaAssistantArknights/MaaAssistantArknights/blob/v6.23.1/src/MaaCore/Config/GpuDeviceSelector.cpp)

以上设置只在根配置接纳。WebUI 提供自动维护、维护时间和缓存清理开关，其余执行环境参数在 TOML 中编辑。

目录缺失、工具不能执行、MuMu 安装是否有效等不能全部在 TOML 解析阶段确认。
当前用户的登录自启通过系统设置的独立开关管理。

## 仅 profile：profiles/<name>.toml

| 字段 | 类型 | 默认 | 当前含义与限制 |
| --- | --- | --- | --- |
| `name` | string，必填 | 无 | 与文件名 stem 完全一致；安全 Windows 文件名，不允许保留设备名、非法字符、尾随点/空格；不能是 `admin`；账号名大小写不能冲突 |
| `enabled` | bool | false | 账号启用开关。多个账号可共用同名模拟器。切号标识来自各自的森空岛手机号，实例名忽略大小写 |
| `emulator` | string? | 首条关联日程的实例，若无关联则取账号名 | 单账号调用和按账号维护时使用的 MuMu 名称。日程执行使用日程自身的 emulator。显式提供时不得为空 |
| `character` | string? | 第一个官服绑定角色 | 在森空岛的官服角色中按规范化后的显示名匹配，重名时报错 |
| `client` | string | `"Official"` | 仅 `Official`，大小写敏感 |
| `schemes` | array<table> | `[]` | 账号的任务方案，供手动运行或全局日程引用 |

profiles 目录只读取直接的 `.toml` 文件，不递归；配置工作区最多 100 个账号文件、总内容最多 2 MiB，
拒绝被当作配置目录/文件的符号链接或 reparse point。备份请使用其他扩展名。
账号固定读取 `<auth_directory>/<name>.json`。名称连同 `.toml` 后缀最多 255 个 UTF-16 单元。

## 账号方案字段

| 字段 | 类型 | 含义 |
| --- | --- | --- |
| `id` | string，必填 | 同一账号内唯一的方案名称，1–60 个 Unicode 字符，遵循 Windows 文件名约束 |
| `tasks` | array，必填 | 非空、无重复的有序业务列表 |

每个 `[[schemes]]` 还可写业务策略或 `[schemes.core.任务类型]`。运行时间属于全局 `[[planning.schedules]]`。

时间统一使用 Asia/Shanghai，不随 Windows 时区改变。游戏日边界 04:00 与排期自然日不同。
业务可能展开为多个 Core/custom 任务，数组顺序是业务顺序。
账号内的方案 id 和根配置中的日程 id 各自独立。

| tasks 枚举 | 当前业务范围 |
| --- | --- |
| `fight` | 剿灭（可关闭）、刷已解锁的活动材料关、芯片与采购凭证补库、后备关卡、活动领奖与商店 |
| `credit` | 好友信用、每日一次借助战 OF-1、信用购物 |
| `recruit` | 公开招募 |
| `rewards` | 日常/周常任务、邮件、限定池赠送的每日免费单抽 |
| `infrast` | 自定义基建排班；单文件或四模式 expert，另可配置加工 |
| `clearance` | 按需执行 SideStory 的首通、剧情、突袭及复刻补三星 |
| `sss` | 按需执行保全派驻，`sss.file` 指定本地作业，可选 `sss.tool_men` 自动编队 |
| `stronghold_protocol` | 按需从终端的常驻入口进入卫戍协议，启动 Core 的刷角标或刷等级奖励流程 |

StartUp/CloseDown、资源准备属于 daemon 生命周期，不在 tasks 枚举里。

## 三层共享：业务策略容器

`fight`、`sidestory`、`credit`、`infrast`、`sss` 均为 table，按字段合并，可放在根配置、账号或方案下。运行哪些业务由 tasks 选取。`sss.tool_men` 的非空对象按职业继承和覆盖，显式 `{}` 清空继承名单。最终名单为空时，原生 `SSSCopilot` 使用游戏内已有编队。
`[sidestory]` 配置 `fight` 的活动策略。普通 `fight` 读取已验证的关卡进度选图，活动任务领奖和商店兑换也在该业务位置执行。需要推进活动时，使用独立方案 `tasks = ["clearance"]`，或用 `tasks = ["clearance", "fight"]` 先补关再刷理智。

## 原生 Core 任务参数

在 `config.toml` 或账号文件中写 `[core.任务类型]`，在账号的 `[[schemes]]` 中写 `[schemes.core.任务类型]`。任务名区分大小写。

```toml
[core.Recruit]
times = 4
level3_recruitment_permit_reserve = 50

[core.Mall]
buy_first = ["招聘许可", "龙门币"]
```

每个账号方案按全局、账号、方案的顺序逐个参数取最后一次显式赋值，对象和数组整体替换，`false`、`0`、`[]` 和 `{}` 都生效。日常用这份配置覆盖业务生成的同名参数，包括运行中临时追加的复刻代理 Fight 和推关 Copilot。活动商店逐瓶补药由执行器在应用配置后设定用药及连战限额。低层 `execution.run` 直接接收调用方提供的原生任务及参数。[执行接口](dev/control-api.md#日常调度可组合控制与维护)

WebUI 将信用、公招和日常领奖的日常选项写入 `core`。活动赠礼开关一起设置四个原生字段，已有分项设置可原样保留。占位提示读取实际继承值。如果 TOML 中的 `core.Fight` 覆盖了刷图用药或碎石设置，对应控件会显示原生参数及其值。清空账号或方案的条目可恢复继承。在全局表单清空模板中带值的 MAA Full Auto 选项会恢复安装值，清空原生选项则从配置中删除。底层字段可直接编辑 TOML。

安装模板只写 Core 必填项和 MAA Full Auto 选用的策略。例如 MaaCore 默认收取会客室留言板，想关闭时可在 `[core.Infrast]` 写 `reception_message_board = false`。原先配置里显式写出的值会继续传给 Core，即使恰好与当前 Core 默认值相同。换班与加工的设施、选中的方案文件和关卡由各次业务生成。[MaaCore 基建参数](https://github.com/MaaAssistantArknights/MaaAssistantArknights/blob/v6.23.2/src/MaaCore/Task/Interface/InfrastTask.cpp#L261)

覆盖 `Fight.stage`、`Copilot.filename` / `copilot_list` 或 `StartUp.account_name` 等业务选定的目标，可能使实际关卡、作业或账号与 MAA Full Auto 的计划及完成记录不一致。基建文件包含多个方案且没有 `period` 时，在 `[infrast]` 填写 `plan_index`。MAA Full Auto 据此选班并检查名单。`[core.Infrast]` 中的 `plan_index` 在提交给 MaaCore 时才覆盖索引。

## 三层共享：fight 的全部字段

## 三层共享：inventory 的全部字段

统一库存保持目标，作为活动刷图、非活动期优先级刷图、加工站常规合成与九色鹿垫刀保留的唯一真源。

| 字段 | 类型 | 默认 | 当前含义与限制 |
| --- | --- | --- | --- |
| `inventory.chips` | u64 或有序映射<string,u64> | 20 | 整数应用于全部 16 种直接掉落芯片/芯片组；也可填中文芯片名→目标库存（不接受双芯片）；下层整表替换，`{}` 关闭 |
| `inventory.purchase_certificates` | u64 | 0 | 采购凭证（红票，4006）库存目标；0 关闭自动补票 |
| `inventory.lmd` | u64 | 1000000 | 龙门币（4001）库存目标，驱动 `CE-6` 刷取；与 `infrast.inventory.lmd_min`（搓玉熔断线）完全独立 |
| `inventory.skill_summaries` | `[u64; 3]` | `[50, 50, 100]` | `[卷1, 卷2, 卷3]` 库存保持目标；`CA-5` 刷取与等效 3 级库存 `s3 + floor((floor(max(0, s1-k1)/3) + max(0, s2-k2))/3)` 比较 |
| `inventory.carbons` | `[u64; 3]` | `[50, 50, 50]` | `[碳, 碳素, 碳素组]` 库存保持目标 |
| `inventory.materials` | 映射<string, u64 \| "+inf"> | 见安装模板 | 白/绿/蓝/紫/金养成材料（`T1`–`T5` 档位默认 + 单项中文名覆盖）；`0` 表示全局不需要（退环境），`+inf` / `"+inf"` 表示永不消耗（如 `固源岩`、`装置`）；下层按单键递归合并 |

安装模板默认：`T1 = 50`、`T2 = 100`（`固源岩 = "+inf"`、`装置 = "+inf"`）、`T3 = 100`（`扭转醇`/`轻锰矿`/`研磨石`/`RMA70-12` 为 `0`）、`T4 = 20`（7 项退环境紫料为 `0`）、`T5 = 10`（`双极纳米片`/`D32钢` 为 `0`）。

## 三层共享：fight 的全部字段

| 字段 | 类型 | 默认 | 当前含义与限制 |
| --- | --- | --- | --- |
| `fight.annihilation` | bool | true | 安排剿灭时先参考森空岛周进度和活动，Core 在结算达到周额度时停止 |
| `fight.sss` | bool | false | 在 `fight` 内自动安排保全派驻（位于剿灭之后、刷理智之前）；全权代理卡不足时按游戏日冷却 |
| `core.Fight.series` | Core 原生整数 | 模板 0 | 由 Core 选择代理倍率。适用于所有 Fight，复刻逐关代理每关单独提交一次 |
| `fight.medicine` | u32，可省略 | 随 Core，当前 0 | 普通刷图的普通理智药上限（最大 2147483647），映射到 Core 的 medicine |
| `fight.originium` | u32，可省略 | 随 Core，当前 0 | 普通 Fight 的碎石上限（最大 2147483647），映射 Core stone |
| `core.Fight.medicine_expire_days` | Core 原生整数 | 模板 2 | Fight 可额外使用此天数内到期的药，0 关闭。活动逐瓶补药期间由执行器限制为每轮最多一瓶 |
| `fight.priority` | array<enum> | `["chips","purchase_certificates","materials","lmd","skill_summaries"]` | 非活动期或活动垃圾时间按顺序检查的补库存优先级；不可重复 |
| `fight.material_stages` | 有序映射<string,string> | `{}` | `priority` 中 `materials` 对应的主线材料关卡；筛选低于 `[inventory]` 目标的材料并优先刷当前库存最低者（同库存按配置顺序打平） |
| `fight.fallback_stages` | array<string> | `["1-7"]` | 全部优先级均满足或当日未开放时的后备关卡，按列表顺序选当日可用者；显式数组必须非空且无重复 |

`fallback_stages` 和 `material_stages` 接受 `PR-A-1`…`PR-D-2`、`AP/CA/SK-1`…`-5`、`CE/LS-1`…`-6`，
以及语法合法的数字章节或 `S`/`R`/`M`/`JT` 前缀主线关卡；不是任意活动关卡。语法合法不保证游戏中实际存在/已解锁。

芯片名和材料名在配置接纳时检查字符串形状；到准备阶段使用冻结的 `item_table` 解析身份，拒绝未知/歧义名称。
配置不接受纯数字物品 ID。

## 三层共享：sidestory 的全部字段

| 字段 | 类型 | 默认 | 含义 |
| --- | --- | --- | --- |
| `sidestory.shop_blacklist` | array<string> | `["数据增补仪","数据增补条","家具零件"]` | 活动商店商品名排除；每个名称非空且无重复，[] 清空名单 |

SideStory 选关与垃圾时间目标均读取 `[inventory].materials`：`0`（全局不需要）在常规选关中排除；未达标优先最低库存，全达标后优先非排除的搓玉效率推荐，无推荐则选最低库存的可刷活动材料。极端情况下若所有活动材料均不需要且无可用搓玉推荐，回退到“全局不需要”中库存最低者。
活动商店需要补丁 Core。普通活动和复刻共用黑名单配置，商品名称直接传给 Core。
[Core 能力](dev/planning-and-execution.md#core-能力门禁)
当前未找到可靠机器可读的动态退环境清单，不能根据能进商店等条件猜测。

活动推进、突袭检查、活动领奖与商店仍由既有 fight 流程自动组织；相关用户策略集中在此分区。
未达目标候选按最低库存选关；全达标后优先使用活动效率推荐，未提供时选库存最低的可刷活动材料。选关和垃圾时间共用排除与目标函数。
进入垃圾时间需要处于活动和区域开放窗口、完成规定关卡，并取得当前商店配置的兑换完成回执。普通活动还要求推荐材料达到目标。复刻活动跳过材料目标检查。活动领奖有独立的回执。
按准备时库存选一次关，不追求逐场重规划或精确停在目标库存。

SSReopen 逐关代理为每关提交一次 Fight，业务参数为 `times=1`。普通药上限可通过 `core.Fight.medicine` 设置。安装模板的临期药设置为两天。活动 Copilot 使用 `use_sanity_potion=true`，并接受 `core.Copilot` 覆盖。

普通活动和复刻的所有关卡均已开放且该账号尚未进入垃圾时间时，如果关卡最晚在本周日 04:00 关闭，则自动剿灭暂缓到活动关卡关闭或账号进入垃圾时间。活动专家刷图在材料明确低于储备目标时默认不限普通药。材料达标且商店未完成时，先用自然理智刷图、领奖并进店。只在商店确认代币不足后补药，每轮最多一瓶，随后重新领奖和进店。该分支对自动刷图应用临期药和碎石限额，确保通过 TOML 覆盖任务参数时也只用一瓶。库存未知时沿用常规配置。

临期药语义依据：[Core v6.23.2 FightTask.cpp](https://github.com/MaaAssistantArknights/MaaAssistantArknights/blob/v6.23.2/src/MaaCore/Task/Interface/FightTask.cpp)。
配置直接使用 Core 的天数参数。

## 信用商店、公招和领奖

| 根层字段 | 安装值或 Core 默认行为 | 用途 |
| --- | --- | --- |
| `credit.support_battle` | true | 允许使用助战打 OF-1，daemon 按账号和游戏日记录完成情况 |
| `core.Mall.visit_friends` | 由 daemon 按游戏日决定 | 确认线索交流达到每日上限后，同账号当天后续信用任务跳过访问。仅遇到灰色「访问下位」按钮时，下次仍会访问。购物和 OF-1 各自照常。手填 true 会强制每轮访问，false 则关闭访问 |
| `core.Mall.shopping` | 随 Core，当前开启 | 信用购物 |
| `core.Mall.buy_first` / `blacklist` | 随 Core，当前两份名单均为空 | 优先购买、排除的商品名或子串 |
| `core.Mall.force_shopping_if_credit_full` | true | 信用溢出时允许 Core 忽略黑名单继续购买 |
| `core.Recruit.times` | 4 | 每轮最大招募数 |
| `core.Recruit.level3_recruitment_permit_reserve` | 50 | Core 确认三星前保留的许可数，0 关闭保留 |
| `core.Recruit.preserve_tags` | ["支援机械"] | 保留命中指定词条的槽位 |
| `core.Recruit.refresh` / `expedite` | true / 随 Core，当前关闭 | 刷新标签、使用加急许可 |
| `core.Recruit.select` / `confirm` | [4,5] / [3,4,5] | Core 必填，指定选择标签及自动确认的星级 |
| `core.Recruit.recruitment_time` | 随 Core，当前三至六星各 540 分钟 | 按星级设置招募时长，覆盖时整表替换 |
| `core.Award.award` | 随 Core，当前开启 | 每日和每周任务奖励 |
| `core.Award.mail` / `recruit` | 均为 true | 邮件、限定池每日免费单抽 |
| `core.Award.orundum` / `mining` / `specialaccess` / `signinevent` | 均为 true | 幸运墙、限时开采、特殊月卡、活动签到 |

公招独立于森空岛库存。活动关卡奖励和兑换属于 Fight 的 SideStory 流程。[Core 任务参数](https://docs.maa.plus/zh-cn/protocol/integration.html)

## 三层共享：infrast 的全部字段

| 字段 | 类型 | 默认 | 当前含义与限制 |
| --- | --- | --- | --- |
| `infrast.file` | 路径? | 无 | 单份 Core 自定义基建 JSON；与非空 plans 互斥 |
| `infrast.facility_order` | array<string> | 见下方顺序 | 固定和 expert 换班使用的设施及顺序。启用换班时须提供，下层列表整体替换上层 |
| `core.Infrast.replenish` | Core 原生 bool | 安装模板为 true，Core 默认为 false | 换班时识别到制造站正在生产源石碎片，Core 会尝试补到最大数量。固定排班和 expert 排班都继承此项 |
| `core.Infrast.continue_training` | Core 原生 bool | true | 启用训练室时，Core 可接续已完成的专精训练 |
| `core.Infrast.dorm_notstationed_enabled` / `dorm_trust_enabled` | Core 原生 bool | 均为 true | 宿舍自动补位时使用未进驻干员、补充信赖未满的干员。各房间是否自动补位由排班文件的 `autofill` 决定 |
| `infrast.plans` | 映射<string,路径> | `{}` | 四模式 expert 文件表；非空时只能且必须含以下四键 |
| `infrast.plans.normal` | 路径 | 无 | 常规排班 |
| `infrast.plans.three_gold` | 路径 | 无 | 三赤金排班 |
| `infrast.plans.orundum` | 路径 | 无 | 搓玉排班；当前配方/库存决定是否继续及切换材料 |
| `infrast.plans.sell_only` | 路径 | 无 | 停止生产源石碎片、继续出售存量的排班 |
| `infrast.plan_index` | u32 或 `"auto"` | `"auto"` | 0 起始方案索引；auto 根据文件方案 period 选择；不是 schedule 编号 |
| `infrast.inventory` | table? | 模板提供下表九项 | 选择 expert 时合并后须提供全部阈值，固定 file 模式不使用 |
| `infrast.processing` | table? | 不启用加工 | 以下加工策略容器（目标水位统一取自 `[inventory].materials`） |
| `infrast.processing.strategy` | 有序映射<string,array<string>> | `{"蚀清:精二":["T4"],"镜匠:精二":["T4"],"年":["T4","T5"]}` | 专职加工干员（支持 `干员名`、`干员名:精一`、`干员名:精二`）→允许产物筛选条件，按键序依次执行；按森空岛干员表过滤持有与精英化阶段；明确拒绝 `九色鹿` |
| `infrast.processing.nine_colored_deer` | table? | 不启用九色鹿 | 九色鹿因果专用配置专栏 |
| `infrast.processing.nine_colored_deer.padding_materials` | array<string> | `[]` | 垫刀消耗原料顺序（支持中文名与 `T1`/`T2` 档位缩写）；保留下限统一取自 `[inventory]`（`技巧概要·卷1` 自动额外保留 `+20`，`技巧概要·卷2` 自动额外保留 `+50`，设为 `+inf` 的原料永不用于垫刀） |

| 字段 | 类型 | 默认 | 含义 |
| --- | --- | --- | --- |
| `infrast.inventory.rock_exit` | u64 | 140 | 固源岩仓库库存 + 两倍待制造件数低于此值时考虑切走，必须 >0 |
| `infrast.inventory.rock_enter` | u64 | 240 | 固源岩仓库库存严格高于此值才可切入，必须高于退出线 |
| `infrast.inventory.device_exit` | u64 | 70 | 装置仓库库存 + 待制造件数低于此值时考虑切走，必须 >0 |
| `infrast.inventory.device_enter` | u64 | 120 | 装置仓库库存严格高于此值才可切入，必须高于退出线 |
| `infrast.inventory.lmd_min` | u64 | 100000 | 龙门币底线，低于时不进入/退出搓玉 |
| `infrast.inventory.gold_low` | u64 | 500 | 赤金低于此数切三赤金，必须 < gold_high |
| `infrast.inventory.gold_high` | u64 | 2000 | 赤金高于此数切回常规 |
| `infrast.inventory.shards_low` | u64 | 10 | 碎片低于此数退出只卖不搓，必须 < shards_high |
| `infrast.inventory.shards_high` | u64 | 100 | 碎片高于此数使用只卖不搓 |

库存策略在三层按字段继承，API 请求进入、日常维持/切换、退出选择均使用同一份有效阈值。

下层明确提供 file 时取消上层 plans；明确提供非空 plans 时取消上层 file；同层二者并存仍拒绝。
完整 plans 字典须在同一层提供，不能跨层凑四个模式。
没有 infrast 业务时可以不配置方案；有该业务时必须选择 file 或完整 plans，不能二者都空。
JSON 存在性、结构、plan_index 越界和 period 匹配在准备方案时确认。
auto 对只有一个且没有 period 的方案取 0；其他情况要求当前上海时间恰好匹配一个方案。
四份文件使用相同的 plan_index/auto 策略；JSON 的 period 只选方案，不负责触发 daemon。
模板的换班顺序为 Trade、Mfg、Control、Power、Office、Reception、Recycle、Processing、Training、Dorm、AssistantChange。Core 按自定义排班模式 10000 处理这些设施，包括加工站换班和更换副手。独立材料制造另行提交 `facility=["Processing"]`。手填 `core.Infrast.facility` 会同时覆盖两种用途。
回收站按选中班次的 `rooms.recycle` 安排干员。省略该字段时 Core 使用默认选人算法，写成空数组或在回收站房间设置 `"skip": true` 可保留原干员。

加工读取同一版游戏表中产出一件材料的 `F_EVOLVE` 配方。MAA Full Auto 的筛选词 `T4`、`T5` 与游戏物品表及社区标准一致，分别对应 `TIER_4`（紫材料）、`TIER_5`（金材料）。具体产物可以填中文名，例如聚合剂；在 `targets` 中将具体材料设为 `0` 表示排除该材料。
`strategy` 按键顺序决定专职干员的执行顺序，干员键支持可选的精英化门槛后缀 `:精一` / `:精二`（如 `"蚀清:精二"`），规划时结合森空岛干员表自动跳过未持有或未达到精英阶段的干员，不允许同一干员重复出现；值中的 token 可为中文材料名、`T4`、`T5`，前缀 `-` 表示排除。
空字符串、首尾空白、单独 `-` 拒绝，未知名称在准备加工目录时拒绝。
显式 `[]` 表示该干员不允许任何产物；只有负项表示在全部目标中排除，存在正项时先取正项再排除负项。
专职干员受 `targets` 水位约束，先满足 T4 紫材料，再考虑 T5 金材料，同级按游戏目录的 `sortId` 排序，只消耗当前库存中的原料。
专职干员 `strategy` 明确拒绝 `九色鹿`，需使用独立的 `[infrast.processing.nine_colored_deer]` 专栏配置。九色鹿先于专职干员运行（未持有九色鹿时自动跳过）：在加工台实时识别因果分子，差值 `gap >= 5`（因果 `0~35`）时按 `padding_materials` 顺序选择单原料配方垫刀（一对多原料如 `碳` 优先 0 龙门币的 `碳素`，`碳素` 优先 `碳素组`，支持 `技巧概要·卷2 -> 卷3` 与 `T1`/`T2` 展开），确保消耗后原料库存不低于 `[inventory]` 保留下限（`技巧概要·卷1` 额外 `+20`，`技巧概要·卷2` 额外 `+50`，`+inf` 原料直接跳过）且本批绝不越过 40；当 `1 <= gap <= 4`（因果 `36~39`）时**不受 `[inventory]` 紫料水位上限约束**，在所有未被排除（未设为 `0`）且原料充足的 T4 紫材料中始终选择当前库存最少者单件吃保底，若心情不足或无可用紫材料则直接停手保住因果。蓝材料（T3）库存保持目标不阻断紫材料（T4）合成。库存与龙门币来自森空岛，执行器确认产出回执后更新本轮余量。[WebUI 填写示例](configuration.md#加工站与九色鹿因果加工)

## 内部执行模型

模拟器预设、StartUp/CloseDown 的调度、重试三次、上海游戏日 04:00 由 daemon 管理。
内部类型化任务模型用于编译后的执行方案，不作为用户 TOML 格式读取。
执行环境只在 config.toml 配置，业务策略按根配置、账号、账号方案三层覆盖。
