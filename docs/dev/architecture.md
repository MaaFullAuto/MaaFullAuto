# 架构与开发指南

## Workspace 分层

| Crate | 职责与边界 |
| --- | --- |
| `planner-core` | 编译 `config.toml` 与 `profiles/*.toml`（含三层继承与严格校验）；通过 SQLite WAL 管理状态事务、业务账本与历史归档 |
| `skland-api` | 认证并观测森空岛角色、库存、养成、基建与剿灭周进度（内含进程级数美 `dId` 缓存与并发合并） |
| `planner-planning` | 纯规划层：只消费冻结输入（游戏表、活动、森空岛快照、账本事实），无网络/模拟器/DLL 副作用，输出业务计划与证据要求 |
| `planner-assets` | 拉取固定 commit 的六张游戏表，调用固定版本 `ArknightsStudioCLI` 导出活动素材并生成导航模板与领奖 ROI |
| `planner-runtime` | 管理受管 Core（`core_mode`）与资源快照、设备抽象（`device::DeviceProvider` / `CoreTransport`）、平台目标元数据（`platform::PlatformTarget`）、GPU LUID 选择、子进程、APK 与缓存维护 |
| `planner-execution` | 在独立执行器中物化冻结计划、加载 `MaaCore.dll` 驱动动态会话，并将回调日志归约为带证据绑定的业务结果与账本事件 |
| `planner-daemon` | 单 actor 协调器、HTTP/RPC/SSE 控制端、内嵌 WebUI、调度/队列/基建复核、登录自启与实例启动服务、维护与通知客户端 |

## 进程与调用边界

```mermaid
flowchart TD
    Client["WebUI / CLI / 控制客户端"] -->|HTTP RPC / SSE| Daemon["planner-daemon.exe"]
    Daemon -->|独立子进程 + JobObject| Executor["planner-executor.exe / planner-worker.exe"]
    Executor -->|进程内 C API / 回调| Core["MaaCore.dll"]
    Resources["官方资源 / 导航素材 / 私有覆盖层"] -->|AsstLoadResource| Core
    Core <-->|ADB / MuMu 增强接口| Game["模拟器中的明日方舟"]
```

- **故障隔离**：`MaaCore.dll` 具有进程内全局状态（如共享资源管理器 `AsstLoadResource`），崩溃会导致宿主退出，因此 daemon 绝不在自身进程内加载 DLL，而是按次拉起受 JobObject 约束的独立执行器子进程，并遵循 `Owned → Ready → Admit → Running → Result` 握手协议。
- **单向数据冻结**：准备层在 daemon 公共锁内冻结 Core、基础资源、热更新、同 commit 六张游戏表与导航素材，再按待办业务拉取森空岛数据并生成 `ExecutorRequest`。执行器进程无凭据、不联网、不读取可变配置，结束后通过带校验和的原子报告文件交回结果；daemon 确认子进程实际退出后才释放模拟器占用与快照 pin。
- **WebUI**：源码位于 [`crates/planner-daemon/web/`](../../crates/planner-daemon/web/)，编译时内嵌进 `planner-daemon.exe`。字段一致性由 `planner-daemon` 单元测试 `web_policy_fields_match_workspace_configuration` 强校验；独立浏览器夹具位于 [`crates/planner-daemon/tests/webui-account.html`](../../crates/planner-daemon/tests/webui-account.html)。

## Core、资源与私有覆盖层

- **绝不污染官方资源树**：官方基础资源与增量热更新发布为不可变内容快照；自定义任务图（`Planner@*`）和私有模板统一写入本次执行的独立只读覆盖层，按「官方资源 → 导航素材 → 私有覆盖层」顺序调用 `AsstLoadResource`。
- **私有模板约定**：任务图位于 [`crates/planner-planning/graphs/`](../../crates/planner-planning/graphs/README.md)，维护型图片位于 [`crates/planner-execution/assets/`](../../crates/planner-execution/assets/README.md)。私有 PNG 统一存放于 `resource/template/custom-maa-planner/` 并带 `custom-maa-planner-` 前缀，避免 Core 递归按后缀查找时误命中官方模板。
- **Core Patch 优先原则**：当 MaaCore 自身已具备对应子系统（编队、商店、Copilot 重开、基建配方、战斗回调等）时，优先在 [`MaaFullAuto/MaaCore-Patches`](https://github.com/MaaFullAuto/MaaCore-Patches) 维护针对 `src/MaaCore/` 的薄补丁，并通过 `CoreCapabilities` 能力门禁控制，避免在 Rust 侧堆砌脆弱的截图翻页与手工 OCR。

## 用 UI 探针排查界面漂移

在测试模拟器复现目标界面（确认 daemon 未占用该实例），使用 `planner-executor.exe --probe-ui` 在 1280×720 分辨率下调试任务图：

```powershell
# 1. 截屏并按 ROI 裁剪排查
planner-executor.exe --probe-ui capture --adb D:/MuMu/nx_main/adb.exe --address 127.0.0.1:7555 --output D:/probe/screen.png
planner-executor.exe --probe-ui inspect --image D:/probe/screen.png --roi 620,625,40,35 --output D:/probe/crop.png

# 2. 试跑单份任务图（可附加 --bindings JSON 传入动态参数）
planner-executor.exe --probe-ui run-graph --core-library D:/MAA/MaaCore.dll --resource-dir D:/MAA/resource --adb D:/MuMu/nx_main/adb.exe --address 127.0.0.1:7555 --graph D:/probe/rewards.json --namespace Planner@Rewards0 --entry Received --out D:/probe/run-01
```

验证通过后，将调整好的同名 JSON 放入 `config.toml` 中 `[advanced].graph_overrides` 指向的绝对目录即可在下一次日程准备热生效；移除覆盖文件即恢复内置资产。

## 构建、测试与 Windows 打包

### 常规检查

```bash
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test -p skland-api -p planner-core -p planner-runtime -p planner-planning -p planner-execution -p planner-daemon
```

Windows 侧额外验证示例配置与发布构建：

```powershell
cargo test -p planner-daemon --test config_examples
cargo build --release -p planner-daemon --bin planner-daemon
```

### Windows 安装包构建

安装包打包脚本位于 [`scripts/build-windows-installer.ps1`](../../scripts/build-windows-installer.ps1)，工具锁文件位于 [`packaging/windows/tools.lock.json`](../../packaging/windows/tools.lock.json)（锁定固定版本 `ArknightsStudioCLI` 的大小、SHA-256 与许可信息，运行时仅校验安装目录旁 `tools/arknights-studio/` 归档，绝不在线下载解包器）。

在原生 Windows PowerShell（需 Rust MSVC、VS Build Tools 与 Inno Setup）中归档目标提交并执行打包：

```powershell
$archive = Join-Path $env:TEMP ("maa-fullauto-" + [guid]::NewGuid() + ".tar")
git archive --format=tar -o $archive HEAD
try {
    .\scripts\build-windows-installer.ps1 -SourceArchive $archive
} finally {
    Remove-Item -LiteralPath $archive
}
```
