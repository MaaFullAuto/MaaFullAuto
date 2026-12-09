# 自定义 Core 资源

本目录保存随执行器内嵌的任务图和实机模板。运行时导出到执行目录的私有
资源覆盖层，不修改官方资源，更新官方 Core/资源或清理临时目录不会删除它们。

- `raid-completion.json`：Core Custom 任务图；Rust 只注入任务命名空间和目标关卡
  代码。选中关卡并 OCR 确认后，以 Core `MatchTemplate` / `RGBCount` 匹配白色、
  灰色标记，分别进入 `Completed` / `Incomplete`，均未命中则进入 `Unknown`。
- `custom-maa-planner/raid-completed.png`：从已完成突袭的战前选关界面裁剪的白色六边形标记。
- `custom-maa-planner/raid-incomplete.png`：从未完成突袭的战前选关界面裁剪的灰色六边形标记。

两张 PNG 均为 1280×720 截图的原始局部（尺寸 60×66，区域 `[1186,82,60,66]`），不含账号信息。搜索 ROI 向四周扩展 4 像素；`pureColor: false` 同时
要求形状和颜色相符。只有明确的灰色结果才允许启动突袭作战；未知结果停止并
走现有失败处理。白色回调和实际突袭胜利均可登记完成状态。

导出时两张图片分别使用 `custom-maa-planner/custom-maa-planner-raid-completed.png` / `custom-maa-planner/custom-maa-planner-raid-incomplete.png`
的专用名称，放入私有覆盖层的 `resource/template`，任务图放入 `resource/tasks/raid.json`；
Core 加载覆盖层后直接负责识别。识别结果、Core 回调证据及
完整截图由 Rust 归档。

Core 字段语义见 [任务流程协议](https://docs.maa.plus/zh-cn/protocol/task-schema.html)。

官方资源通过版本检查及 ZIP 快照更新，不使用 `git pull`，也不把自定义文件作为
untracked 文件放进官方目录。自定义覆盖层单独加载。Planner 的 PNG 统一放在
`resource/template/custom-maa-planner/` 下，文件名带 `custom-maa-planner-` 前缀，
任务图按 `custom-maa-planner/custom-maa-planner-*.png` 的完整相对路径引用。
加工模板的文件名为 `custom-maa-planner-processing-material-<材料ID>.png`。
自定义任务节点名使用 `Planner@` 命名空间。明确源石碎片配方由补丁 Core 的原生 Infrast 参数提供。
