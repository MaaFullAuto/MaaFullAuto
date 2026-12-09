# 安装、启动与登录自启

支持 Windows 10/11 x64。安装程序生成 `maa-fullauto-<版本>-windows-x64-setup.exe`，默认安装到当前用户的本地程序目录（`%LOCALAPPDATA%\Programs\MAA Full Auto`），无需管理员权限。

## 运行依赖

安装包内嵌固定版本的 Microsoft .NET 8 x64 Runtime（供资源解包工具使用）与 Visual C++ x64 Runtime（供 MaaCore 使用）：
- 按用户安装直接复用系统已有运行库。
- 如需由安装包自动安装共享运行库，可使用管理员模式运行 `/ALLUSERS`，安装程序会核对版本与内嵌文件校验和后补装缺失组件。

卸载程序只移除程序文件，保留用户目录（`%LOCALAPPDATA%\MAA Full Auto`）中的配置、凭据与历史状态。

## 手动生命周期

在安装目录运行：

```powershell
.\planner-daemon.exe start
.\planner-daemon.exe ctl daemon.status
.\planner-daemon.exe restart
.\planner-daemon.exe stop
```

- 默认使用 `%LOCALAPPDATA%\MAA Full Auto` 作为工作区根目录（`config.toml`、`state/` 等均在其下），也支持显式传入 `--config <路径>` 与 `--state-dir <路径>`。
- 独立启动支持 `--web-port <端口>` 临时覆盖监听端口；前台调试可使用 `run --config <绝对路径> --state-dir <绝对路径>`。
- `stop` / `restart` 会排空当前工作并等待旧进程实际退出；紧急情况下可用 `stop --force` 合作取消并强制收尾。

## Windows 登录自启与 MuMu

在 WebUI 的「系统设置」勾选「登录 Windows 后启动后台」并保存后，会在当前用户注册表项 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` 下写入 `MAA Full Auto`，命令携带当前安装路径及 `--config`、`--state-dir` 参数：

- 仅修改当前用户权限下的启动项，在下次登录 Windows 时生效，保存开关不会立即启停正在运行的 daemon。
- Windows Run 项受 260 字符命令行长度限制。
- 每次 daemon 启动时会自动尝试拉起所有已启用账号绑定的 MuMu 实例；运行中的日常排期不管理模拟器开关机，仅连接已运行且属于当前登录会话的实例。

## 老板键（Alt+Q）

交互桌面会话中的 daemon 会注册全局热键 **Alt+Q**：
- 按一次隐藏所有已配置账号绑定的运行中 MuMu（含已禁用账号的绑定），再按一次恢复显示；不操作未配置的模拟器，不启停实例。
- 请先在 MuMu 设置中关闭 MuMu 自带的 `Alt+Q` 老板键，避免热键冲突（冲突记录在 daemon 日志 `boss_key` 阶段）。
- 隐藏状态仅保存在当次 daemon 进程内存中，重启后首次按键仍执行隐藏。
