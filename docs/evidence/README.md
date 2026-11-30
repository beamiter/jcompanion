# 验收报告与本地归档

本目录提交各阶段的精简报告。完整运行目录、截图、候选二进制、原始日志和源码重建快照保留在本机，未随源码发布；报告中的绝对路径及证据子目录引用用于定位这些归档。

新增 Responses 低成本验收使用[独立的批准计划](../responses-acceptance.md)：
离线请求预览、模拟/本地合同、批准后的真实 API 和组织账单核对分别记录。
旧二进制的真实 API 结果见 [2026-11-30 历史记录](eva-plan-2026-11-30.md)，
不作为新计划已经获得批准或已经执行的证明。

- [新工具离线验证结果](responses-acceptance-offline-2026-11-30.json)：171 项相关 Rust 测试、35 项 runner 测试、320 项环境可执行的工作区测试、严格 Clippy、release 构建及无凭据计划复核通过；3 项既有语音 Unix socket 测试受本地 EPERM 限制。随后 [CI 完整工作区及 IPC 验收](https://github.com/beamiter/jcompanion/actions/runs/46451485103)通过全部 323 项 Rust 测试和各 IPC 合同；本机临时代理端口策略另有跨命令离线复核。
- [待批准的完整请求数据](responses-acceptance-review-2026-11-30.json)：公开的审阅副本，包括三个首请求、固定工具参数/返回值、动态续接边界和 USD 0.03 累计本地预留上限。它不能直接执行，也不代表已批准；本轮真实 API 请求为零。

最近一次默认启动检查点：

- [`default-eva-jwm-checks-2026-11-01.json`](default-eva-jwm-checks-2026-11-01.json)：
  四端缺省启用 Shared Eva，JWM 默认启动一个协调器；未设置共享模式或呈现回执环境
  开关、未手动启动协调器的原生七站往返通过。相关 Rust 测试 25 项、分类器五项通过。
  额外 WM 重启探针的身体恢复未通过，失败报告保留。系统 JWM 替换仍需本机管理员
  安装已验证二进制；四端配置、二进制与当前会话协调器已应用。

此前的视觉检查点为四终端共享 Eva 的原生工作区：

- [`four-native-visual-checks-2026-11-01.json`](four-native-visual-checks-2026-11-01.json)：
  Anvil / Forge / Ember / Frost 的 Block、Chat、窄窗、宽窗和缩放共 12 个场景，
  以及保持同一身份的七站交接。相关 Rust 测试 38 项、GTK 原生 widget 两项、
  身体分类器五项通过。结论限于隔离 Xvfb/JWM GLX 的 X11 视觉范围，完整原图与
  HTML 报告仍保留在本地；不提升整体方案或物理设备验收状态。

此前的功能检查点为 Eva 语音回复的显式审阅保存：

- [`voice-text-checks-2026-10-31.json`](voice-text-checks-2026-10-31.json)：187 项共享工作区测试、5 项语音文本 IPC 合同（另复验历史 5 项、撤除与旧版 21 项、进程故障）、Eva 包 317 项测试、真实 Eva 代码的私有链路（审阅→批准→遗忘），以及四端原生窗口检查。原生检查中的 Eva 为协议层驱动；未接真人语音、实体音频或官方 API。

此前的检查点为四端显式只读对话历史：

- [`history-view-checks-2026-10-31.json`](history-view-checks-2026-10-31.json)：178 项共享工作区测试、5 项历史 IPC 合同、21 项撤除与旧版 IPC 合同、进程故障套件，以及 Forge／Anvil／Ember／Frost 单窗口离线原生检查（分页、锁屏撤回、锁定中拒绝、解锁重载、观察者丢失撤回）。截图为人工审阅，未做 OCR 断言。

上一检查点为原操作延迟回执补录：

- [`delayed-receipts-checks-2026-10-31.json`](delayed-receipts-checks-2026-10-31.json)：159 项共享工作区测试、314 项 Eva 包测试、41 项桥接测试、17 项 daemon IPC 合同、10 项观察进程检查、两条私有对话链路及 6 项隔离原生音频执行。
- [`closing-workspace-tests-2026-10-31.txt`](closing-workspace-tests-2026-10-31.txt)：撤回未完成历史界面原型后的 159 项工作区测试结果。

延迟动作链路的桌面端是 IPC stand-in；音频使用隔离图和合成音源。该结果不代表真人语音、官方模型 API、真实桌面动作或完整方案验收通过。各历史报告仍以自身记录的源码、二进制和后端范围为准；GTK 的旧 VTE 标注更正见[落地与待办](../implementation-status.md)。

上次推送前仅统一 Rust 格式、更新冻结包校验摘要和整理提交内容。当前用户服务未替换；封存的历史界面原型已被本轮重写的实现取代。
