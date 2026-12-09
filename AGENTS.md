# MAA Full Auto — Agent Instructions

## 命名与分层边界

- **对外产品与仓库**：产品展示名为 `MAA Full Auto`，仓库为 `MaaFullAuto/MaaFullAuto`，Web 路由前缀 `/maa-fullauto/webui/`，安装包前缀 `maa-fullauto-`。
- **内部稳定标识**：Rust crate 名（`planner-core`、`planner-planning`、`planner-runtime`、`planner-execution`、`planner-assets`、`planner-daemon`、`skland-api`）、二进制名（`planner-daemon.exe`）、MaaCore 私有任务前缀（`Planner@*`）与私有模板目录（`custom-maa-planner/`）有意保持不变，除非用户明确要求，不要跨层重命名。

## 架构不变量与常见陷阱

1. **纯规划与实机执行分离**：
   - `planner-planning` 只接收已冻结的输入（游戏表、活动、森空岛快照、账本事实），不得发起网络请求、调用 MuMu 或加载 MaaCore。
   - `planner-execution` 负责实机驱动与回调证据归约；只有带绑定日志行号的 `LedgerEvent` 才能由 `planner-daemon/src/ledger.rs` 持久化进 SQLite。
2. **TOML 严格校验 vs SQLite 向后兼容**：
   - 面向用户的 TOML 配置结构使用 `#[serde(deny_unknown_fields)]` 拒绝未知/已移除字段。
   - 持久化在 SQLite 中的结构（如 `Schedule` 及其嵌套字段 `Sidestory`、`InventoryConfig`）**不得**使用 `deny_unknown_fields`，避免旧版本已入库的排期或复核记录在升级重启后反序列化失败。
3. **修改配置字段或默认模板时的联动检查**：
   - `example.toml` 通过 `include_str!` 编入 `DEFAULT_CONFIG`，会被大量单元测试直接引用；新增开关优先使用 `#[serde(default)]` 且在 `example.toml` 中保持安全默认值，避免破坏已有测试断言。
   - 增删策略字段时同步更新 `crates/planner-daemon/web/schema.js`，其合法性由 `planner-daemon` 的 `web_policy_fields_match_workspace_configuration` 测试强校验。
4. **Core Patch 优先于脆弱的图像/OCR 绕过**：
   - 当 MaaCore 自身已拥有对应子系统（编队、商店、Copilot 重开、基建配方、战斗回调等）时，优先在配套补丁仓库针对 `src/MaaCore/` 编写薄补丁（绝不修改上游 `resource/`），并在 `crates/planner-runtime/src/core.rs` 的 `CoreCapabilities` 中添加能力门禁（`core_patch_required:<feature>`），避免在 Rust 侧维护脆弱的截图翻页与手工 OCR 编队。
5. **业务硬约束**：
   - 保全派驻（`SSSCopilot`）绝不因漏怪主动撤退重打；同一轮内只要触发过任意 `SSSCopilot` 实战，绝不再执行全权委托（`全权代理`）。
   - `skland-api` 静态链接在常驻 `planner-daemon` 进程内，通过 `device::cached_device_id` 复用数美 `dId` 并合并并发请求，不要在调用方绕过该缓存频繁直调 `fetch_device_id`。
   - 规划与执行层不管理模拟器开关机生命周期；MuMu 实例启动只由 daemon 启动服务负责。

## 验证与交付检查

在提交前至少运行并确认全部通过：

```bash
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test -p skland-api -p planner-core -p planner-runtime -p planner-planning -p planner-execution -p planner-daemon
```

- 修改 `example.toml`、`examples/`、安装脚本或 Windows 专用代码时，还需在 Windows 侧验证 `cargo test -p planner-daemon --test config_examples` 与 `cargo build --release -p planner-daemon --bin planner-daemon`。
- **实机部署安全步骤**：替换运行中的 `planner-daemon.exe` 或 `MaaCore.dll` 前，必须先通过 `/api/rpc` 查询 `daemon.status`，确认 `active_runs` 为空且无进行中的模拟器作业后再停服；替换后核对目标文件 SHA-256，使用带引号的完整路径参数重启 daemon，并验证 `daemon.status` 返回 `config_valid: true` 且日志无报错。

## 按需查阅的参考文档

仅在任务涉及对应领域时阅读，无需预加载全部文档：

| 任务领域 | 查阅文档 |
| --- | --- |
| 配置 schema、继承合并与默认策略 | `docs/config-schema.md`、`docs/configuration.md` |
| 刷图选关、加工站、剿灭、推关与保全规划 | `docs/dev/planning-and-execution.md`、`docs/configuration.md` |
| MaaCore 集成、自定义节点、回调与回执 | `docs/dev/architecture.md`、`docs/dev/core-task-nodes.md`、`docs/dev/planning-and-execution.md` |
| 运行层快照、MuMu/GPU、维护与素材导出 | `docs/dev/runtime-and-maintenance.md`、`docs/dev/skland-api.md` |
| 控制 API、WebUI 边界与持久化状态 | `docs/dev/control-api.md`、`docs/webui.md` |
| Windows 安装、自启与打包脚本 | `docs/install.md`、`docs/dev/architecture.md` |
