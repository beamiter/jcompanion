# Eva 认知循环 · decision v2

依据 2026-11-03《ASCII Organism × GPT 智能生命体设计 v2.0》第 04、07–09、11、12、16 节与附录 A/B。
本页说明已落地的部分、证据类别和尚未实现的部分。下文各轮“没有运行真实 API”描述的是该轮历史证据，不能作为当前整个仓库的状态摘要。

**2026-12-01 验收进展。** 生产协调器已使用合成任务与记忆通过真实 Responses 文本、严格结构、四请求只读工具及用量验收。[本次小额验收](responses-acceptance.md) · [11 月 30 日联合验收记录](evidence/eva-plan-2026-11-30.md)

## 已落地

| 模块 | 内容 |
|---|---|
| `crates/companion-cognition`（新，纯逻辑） | 决策 v2 契约与严格解析；附录 B 提交校验；任务事实世界模型与作用域快照；语义手势→本地行为编译；主动唤醒过滤；预留/结算式金额账本；操作生命周期 |
| `companion-core::behavior` | `Scheduler::direct(Directed)`：经校验的认知行为在本地按截止时间播放，让位于输入避让、待审阅、聆听与说话，遇锁屏/隐藏/身体迁移/用户输入/工作事实变化即结束 |
| `companion-openai` | 可选配置 `decision`、`reasoning_effort`、`daily_budget_usd`、`price_usd_per_mtok`；`request_v2`/`response_v2`。v1 五字段 `Suggestion` 原样保留，旧 `provider.json` 不变 |
| daemon | 显式对话在 `decision: "v2"` 时走认知回合：任务回执进入世界模型 → 按上下文作用域构建快照 → 请求前写入运行时信封 → 响应到达时本地校验 → 采纳的手势驱动身体、文字回到原卡片；`usage-ledger.json` 请求前预留、结束后按 usage 结算 |

### 决策契约

`eva_decision_v2` 严格 JSON Schema，每个对象 `additionalProperties:false` 且全部字段 required：

```json
{
  "mode": "silence | reply | offer_help | report_status | ask_clarification",
  "utterance": "…",
  "gesture": "sit_at_anchor | look_at_ref | guard_task | stretch | peek | retreat | celebrate_briefly | rest | null",
  "attention_ref": "task:<id> | null",
  "evidence_refs": ["evt:task:<id>:<rev>:<status>", "mem:<n>", "sel:<source_event_id>"],
  "proposal": {"kind": "get_task_status | open_task_view | offer_agent_task | request_context_access", "target_ref": "…", "summary": "…"} ,
  "memory_candidates": [{"scope": "task | project | global", "content": "…", "evidence_refs": []}],
  "explanation": "一两句用户可见理由"
}
```

解析层（`decision::parse`）：逐层拒绝重复键；缺失的可空字段不当作 null；引用只允许 `[A-Za-z0-9_.:-]`；文本禁止终端/C1 控制字符；`silence` 不得带文字、建议或记忆；`offer_help` 必须带建议；`report_status` 必须带证据；指向型手势必须有目标。不会从"看起来像 JSON"的普通文本里抽取控制指令。

校验层（`validate::commit`，附录 B）按序检查，任一失败则**整条决策不生效**：

1. `goal_generation`（显式取消、锁屏递增）与 `policy_revision`（记忆暂停/作用域、舒适设置递增）未变；未过截止时间。
2. 所有 `evidence_refs`（含记忆候选的引用）都是本轮信封里提供的证据 —— 伪造即 `forged_evidence`。
3. `attention_ref`、`proposal.target_ref` 属于本轮有效目标。
4. 记忆候选的 task/project 作用域在本上下文存在。
5. `celebrate_briefly` 必须引用该目标**当前仍有效**的 succeeded 事实，`guard_task` 同理需要 failed 事实；无对应证据为 `unsupported_claim`，事实已被新版本取代为 `stale_evidence`。
6. 来源 pane 已切换：文字只回原卡片（`generated_for_previous_context`），不对新上下文施加身体行为；来源宿主当前不持有身体或桌面锁定时同样不施加行为。

采纳后：手势编译为带截止时间和结束条件的本地姿态；建议只显示为"尚未执行，需要你确认"；记忆候选只显示为"待审阅（尚未保存）"，写入仍走现有 MemoryPropose/MemoryApprove。被拒绝的决策不进入对话历史正文。

### 世界模型与快照

只保存认证过的任务回执（task/revision/status），每任务保留最近 4 条；同 revision 同 status 的重复投递不是新事实，旧 revision 被拒绝。快照按作用域投影：同一显式项目内的任务（可跨宿主，标注 `other_host_same_project`），或无项目绑定时仅本宿主的当前任务；最多 8 条，当前任务优先；被取代的事实标为 `historical`。记忆与一次性批准的选中文本以 `mem:n` / `sel:<id>` 证据传入，作为不可信用户数据，不进入 developer 指令。

### 金额预算

价格表 `openai-standard-text-2026-11-03`：gpt-6-luna 0.10/0.50，gpt-6.1-sol 2.00/10.00，gpt-6-astra 10.00/50.00（美元/百万 token），可用 `price_usd_per_mtok` 覆盖。v2 必须有已知价格。只要价格已知（含 v1 配置），每个请求都会预留：请求字节数作为输入上界（一个 token 至少一个字节）+ 完整输出额度（含计费推理）。拿到 usage 后按实际结算；超时、断线、429、incomplete 等未返回 usage 的情况按全额计入 `unknown_billing`；只有未发出的请求（缺少凭据、本地准入失败）才释放。重启时未结算的预留按全额计费。日预算缺省 2.00 美元（UTC 日），后台子预算 0.10 美元且在日预算 80% 处停止 —— 后台目前没有调用方，见下文。账本损坏或不可写时拒绝新的计价请求，不会归零。

## 配置示例（仅示例，本仓库未启用）

```json
{
  "enabled": true,
  "provider": "openai_responses",
  "endpoint": "https://api.openai.com/v1/responses",
  "model": "gpt-6.1-sol",
  "structured_outputs": true,
  "max_output_tokens": 1024,
  "timeout_ms": 45000,
  "max_requests_per_session": 12,
  "decision": "v2",
  "reasoning_effort": "low",
  "daily_budget_usd": 0.5
}
```

`max_output_tokens` 包含推理 token；推理预算不足会在可见回复出现前返回 incomplete，此时按失败处理且不应用任何动作。

## 证据

| 类别 | 内容 | 状态 |
|---|---|---|
| 离线单元 | `companion-cognition` 35 项、`companion-core` 新增 3 项、`companion-openai` v2 固定样本 5 项、daemon 预算账本/渲染/v2 mock 传输 11 项 | 通过 |
| 模拟服务 | `tests/cognition_contracts.py`：真实 daemon + 真实 IPC，仅 debug 构建存在的固定样本传输（`EVA_COMPANION_FIXTURE_TRANSPORT=1`，release 二进制不含该开关），6 项；每项均经变异验证（删掉 `scheduler.direct`、放开作用域、跳过伪造证据/成功声明检查、忽略上下文切换、跳过结算，均被对应用例杀死） | 通过 |
| 真实 API | P0 plain/structured 冒烟、usage 与账单核对 | **未运行**（需要显式授权与凭据） |
| 原生桌面 / 物理音频 | 四终端呈现、Eva 语音 | 本轮未涉及 |

对应验收编号：A03（无新事实零请求，单元 + 模拟服务）、A04、A05、A07、A08（取消）、A12、A16（429/incomplete/取消）、A17（单元）、A19（单元）。

## 主动提示（2026-11-04 第二轮）

`provider.json` 设 `"proactivity": "companion"`（需 `decision: "v2"`；缺省 `quiet`）后，失败 / 待审阅 / 成功的任务回执进入唤醒过滤；通过后启动一个**后台认知回合**，结果经同一套提交校验，再以 `CognitionNotice` 送到持有身体的宿主。完整规则见 [cards-and-consent](cards-and-consent.md#proactive-notices)，要点：

- 硬过滤：quiet、锁屏/桌面未知、后台预算（日预算 80% 或后台子预算用尽）、身体宿主未协商提示能力或其上下文看不到该任务、同因 30 分钟内已提示（被关闭后 4 小时）、每小时 2 次；打字、语音租约或已有在途请求时延后，超过 5 分钟或事实已被新版本取代则丢弃。
- 后台回合有**独立槽位**：不阻塞显式提问，不阻塞语音预检；不写对话历史；按后台通道预留与结算。请求只带触发事实和作用域快照，固定规则默认 silence。
- silence、被拒绝的决策、供应方错误都不显示；采纳的手势可以驱动身体。提示只含文字、"为什么"、证据 ID 和未执行建议的标签。
- 宿主协商 `cognition_notice_v1`（排在 `voice_text_v1` 之后，旧协调器会让宿主降一级）；宿主丢弃无效或不属于当前项目/pane 的提示，项目切换、断线、锁屏撤回时清空，最多保留 4 条，真正显示后才发送一次 `CognitionNoticeDisplayed`；`CognitionNoticeDismissed` 使该原因静默 4 小时。
- 四终端：anvil/forge 卡片顶部显示提示与"Dismiss notice"，停靠按钮变为 "Eva •" 并以首行作提示；ember 卡片同样显示，停靠按钮带标记，显示回执随原生帧呈现确认后发送；frost 卡片显示提示，"Acknowledge notice" 由用户确认已看到。

证据：协议 3 项、宿主提示板 4 项、cognition 新增 1 项、适配器 1 项、后台槽位 2 项单元测试；`tests/cognition_contracts.py` 新增 7 项真实 daemon IPC 用例（共 13 项），变异验证见提交说明。**仍未运行真实 API**；四终端的界面改动经编译与各自测试套件，未做原生桌面截图验收。

## P2：目标与证据化记忆（2026-11-04 第三轮）

- **证据化记忆**：记忆库升级到 schema 2（一次加法迁移，旧条目视为用户写的笔记），每条记录来源（用户 / Eva 建议并经你批准）、种类（笔记 / 偏好 / 项目知识 / 经验）和引用的证据 ID；审阅摘要覆盖这些字段。模型快照里的 `mem:<n>` 带条目 id、revision、来源和种类。
- **候选只能经审阅入库**：决策里的记忆候选变成发给原宿主的 `CognitionProposal`，背后是一条绑定原连接与上下文的普通记忆审阅；你批准确切文本后才提交。拒绝、上下文变化、摘要不符都不会入库，后续也不会被召回（A11）。
- **纠正**：候选可用 `supersedes: "mem:<n>"` 指向本轮快照里的条目（同作用域），批准后按 revision 检查原地更新同一条目；之后的快照只看到新值（A10）。旧值历史不保留。
- **目标**：`watch_task` 建议经批准、或宿主上的"任务结束时告诉我"按钮，生成持久化目标（`goals.json`，24 小时有效）。重启后继续，任何持有该任务的终端的回执都算（A12 的作用域规则仍适用于列表与取消）。完成通知在本地生成、不调用模型，送到持有身体的宿主，即使它在另一个项目；那个宿主不能显示通知时会等待。
- **协议**：`cognition_proposal_v1`（排在 `cognition_notice_v1` 之后），四终端卡片显示建议的确切内容与"Approve / Decline"、"Tell me when this task finishes" 按钮、正在盯的任务列表与每项 "Stop"。

证据：memory 新增 4 项（含真实 schema-1 文件迁移）、cognition 新增 5 项、协议 2 项、宿主提议板 3 项；`tests/goal_memory_contracts.py` 7 项真实 daemon IPC 用例，8 个变异全部被抓到。四终端编译并通过各自的 Eva 相关测试（anvil 18、ember 6、frost 19、forge 16），未跑完整套件（磁盘空间不足），未做原生截图验收。本机真实 `memory.sqlite` 为 schema 1、0 条，迁移已在副本上演练。

## P3：只读工具循环（2026-11-04 第四轮）

- `provider.json` 设 `"tools": true`（需 decision v2，缺省关闭）后，显式对话可调用 `get_task_status`、`search_memory`、`list_goals`、`get_plan_progress`、`get_project_validation_history` 和 `get_retained_plan_report`。计划工具与计划面板使用同一份状态。 [计划进度工具](organism-plan-runtime.md#plan-progress-in-eva-dialogue) · [项目验证历史](organism-plan-runtime.md#project-validation-history-in-eva-dialogue) · [归档报告查询](organism-plan-runtime.md#retained-plan-reports-in-eva-dialogue)
- 循环按附录 C：严格 function 工具、`parallel_tool_calls:false`、每次响应至多一个调用；`store:false` 下把模型自己的加密推理项和 function_call 项原样带回，再附上真实的 `function_call_output`；每回合最多 4 次请求，最后一次 `tool_choice:"none"`，仍调用则结束回合（`provider_ToolLoop`）；回合之间取消立即结束。
- 每次调用先以 dispatched 写入 `operations.json` 再执行，执行后以本地回执结算；只存工具名、参数摘要、状态和 call id。账本不可写就拒绝调用；崩溃后遗留的 dispatched 变为 unknown，不重跑（A09）。
- 工具输出只作为 `function_call_output` 数据进入下一请求，固定规则不变（A13）；它返回的任务回执和记忆条目加入本回合信封，最终决策可以引用，其余仍按伪造拒绝（A04）。越界目标、未知工具、畸形参数、未授权的记忆作用域都不执行，只把错误返回模型。
- 每次请求单独预留与结算；卡片列出使用的工具。

证据：cognition 新增 4 项、适配器 4 项、daemon 账本 3 项与回合槽位 3 项单元测试；`tests/tool_contracts.py` 4 项真实 daemon IPC（模拟服务），变异验证 6 项：去掉证据并入、记忆作用域同意、操作记录、推理项回传、两道可见性检查同时去掉均被抓到；只去掉其中一道可见性检查时另一道仍拦截。**未运行真实 API**；`include: ["reasoning.encrypted_content"]` 与无状态续接的真实服务端行为尚未验证。四终端无改动。

## P3 后半：Agent 委托（2026-11-04 第五轮）

- 决策里的 `offer_agent_task` 对支持 `cognition_delegation_v1` 的宿主变成可批准的 `AgentTask` 提议（标题 + 目标：模型的摘要、可见说明与引用的证据，并注明未附终端输出）。其余宿主仍只看到文字。
- 批准后：`operations.json` 记录绑定到该宿主的 `agent.handoff` 操作（只存摘要，不存目标文本），并自动创建 7 天的盯任务目标，向宿主发送 `AgentHandoff`。
- 宿主打开**现有的**任务编写器并预填。你在那里修改目标、选择仓库、Agent 与验证命令，然后创建任务；启动 Agent 与其中每一次批准仍由任务面板负责（设计第 12、17 节："维持原任务系统的审阅与执行范围"）。
- 回执：编写器打开 / 关闭（操作取消、目标停止）/ 不可用（失败）/ 任务已创建（运行中），之后任务运行时的状态与验证结果每次变化都上报，重新接入后会重发。只有绑定的宿主、只针对它创建的那个任务、只按合法状态迁移才被接受。
- 映射：工作中 → running；待审阅 → needs_review（不算完成）；已完成 → succeeded；失败 → failed。**只有验证通过的"已完成"才是已核实成功**（"accepted ≠ succeeded"）。目标把待审阅、失败、完成变成本地通知（"交给 Agent 的任务「…」需要你审阅（验证通过）"）。
- 重启：协调器重启后操作为 unknown，直到同一宿主再次上报；宿主自己重启会丢失关联，操作保持 unknown，不做猜测（A09）。
- 终端：anvil、forge 已接入（Eva 卡片的提议 → 应用消息 → 预填编写器；编写器关闭时只报告一次"已放弃"；任务创建与每次任务面板刷新时上报状态）。ember、frost 随后接入（各自原有编写器：ember 的 egui 窗口、frost 的 Tasks 面板；关闭草稿只报告一次放弃，草稿文字保留但不再关联）。

证据：协议 1 项、宿主交接板 2 项、daemon 账本 3 项单元测试；`tests/delegation_contracts.py` 7 项真实 daemon IPC（宿主一侧由测试扮演），变异验证 7 项全部被抓到（其中一项最初暴露了测试读到旧缓冲消息的问题，已修正）；anvil、forge 各 3 项编写器 GTK 测试在 Xvfb 下通过（新增"Eva 交接是普通未提交草稿、关闭只报告一次"）。**未运行真实 API，也未用真实 Agent 跑通完整流程**；ember、frost 尚未接入。

## 尚未实现

- 经验提炼、持久化世界事实、记忆冲突的"待确认"状态与历史版本；目标目前只有"盯任务结束"一种。
- 宿主的记忆页面还不显示来源与种类（wire `MemoryEntry` 未改）。
- `session.open` 与桌面动作；以真实 Agent 与验证命令跑通演示三的端到端验收。
- 语音认知委托（P4）。
- 用户可调的主动程度 / 表达风格 / 动作幅度选项与"为什么提醒我"检查面板（提示卡片已显示理由与证据，但没有独立面板）。
- 提示不持久化，也不进入对话历史。
