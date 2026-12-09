# 运行层与维护

`planner-runtime` 与 `planner-assets` 负责外部环境、快照、设备与维护操作，不拥有调度器或业务账本，也绝不管理 MuMu 模拟器开关机生命周期。

## 受管 Core 与资源快照（`core_mode`）

快照存放于 `<runtime_directory>/snapshots/`，ZIP 在隔离 staging 校验、防路径穿越/重解析点检查并 fsync 后原子发布为不可变内容快照，原始 ZIP 随后删除。

- **`core_mode = "patched"`（默认）**：
  - 自动查询 `https://api.github.com/repos/MaaFullAuto/MaaCore-Patches/releases/latest`，校验 `MaaCore-custom-win-x64.zip` 资产大小与可选 SHA-256 digest，解包后通过独立 `CoreProbe` 核验 `AsstGetVersion()` 包含对应 `+patches.<rev>`，以 `Kind::PatchedCore` 独立缓存。
  - 未设置 `advanced.resource_directory` 时，同时准备并复用 `Kind::Core` 官方基础资源快照（提供 `PaddleOCR/`、`onnx/`、`minitouch/` 等基础文件）以及 `MaaResource` 增量热更新快照。
- **`core_mode = "official"`**：
  - 查询 `https://api.github.com/repos/MaaAssistantArknights/MaaAssistantArknights/releases/latest`，通过 HTTP Range 按需仅读取原生执行库与 `resource/`（不下载 WPF GUI 及其依赖），核验强 ETag、ZIP 成员校验和与 `CoreProbe` 版本。
- **开发覆盖**：本地调试未发布的补丁 DLL 时，可通过未公开环境变量 `MAA_FULLAUTO_CORE_LIBRARY` 临时覆盖 DLL 路径。
- **不可变资源事务**：`resource.update` 绝不原地修改用户指定的 `advanced.resource_directory`，而是复制基底到新快照合并官方增量；任一准备步骤失败严禁静默回退旧版 Core。

## MuMu 发现与 GPU 选择

- **MuMu 定位（`mumu::locate_root`）**：显式路径须为绝对且无 reparse point 的有效根（含 `nx_main/MuMuManager.exe` 与 `nx_main/adb.exe`）；省略时自动扫描注册表与常见安装目录并去重，0 个或多个候选时报错要求在 `config.toml` 中指定 `mumu`。
- **GPU OCR 选择**：`ocr.backend = "gpu"` 时，每个新执行器在加载 Core 资源前动态解析目标显卡的当次 Windows 适配器 LUID（优先 `ocr.instance_path`，其次唯一匹配的 `ocr.description`）并传入 MaaCore；模拟器渲染显卡由 MuMu 自身设置。

## 游戏维护、素材导出与缓存清理

- **每日 APK 更新与资源就绪**：
  - 启用 `maintenance = true` 后按上海时间 `maintenance_time`（默认 `11:00`）检查官服最新 APK；若任一账号在上海时间 `[06:00, 12:00)` 内完成一次整项成功日常（含自动重试），自动免除当日尚未派发的 APK 检查。
  - 仅检查并更新已运行且属于当前 Windows 会话的绑定实例。安装新版后登记独立资源下载任务，使用私有节点等待全屏黄色 `GameStart.png` 就绪证据（绝不触发自动登录），确认后执行 `CloseDown` 关闭游戏并清除 pending 状态。
- **活动素材导出（`planner-assets`）**：
  - 从 `ArknightsAssets/ArknightsGamedata` 锁定同一 40 位 commit 原子拉取六张游戏表（stage/zone/activity/campaign/building/item）。
  - 调用随安装包交付并经 SHA-256 校验的 `ArknightsStudioCLI` 导出当前活动商店入口、就绪图与领奖横幅模板，按素材身份缓存复用。
- **安全缓存清理（`cache.clean`）**：
  - 受 `cache.core_keep`、`cache.apk_days`、`cache.download_days`、`cache.cache_days` 控制；`Kind::PatchedCore` 与 `Kind::Core` 分别保留最新 `core_keep` 份快照，避免互相驱逐。
  - 严格保护运行中、待恢复任务持有的 pin、活动未结束的素材以及所有非受管用户文件；开启 `cleanup = true` 后仅在启动 60 秒后且空闲排他时按 24 小时节流自动执行。
