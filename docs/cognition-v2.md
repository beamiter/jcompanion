# Eva 认知循环 · decision v2

依据 2026-11-03《ASCII Organism × GPT 智能生命体设计 v2.0》第 04、07–09、11、12、16 节与附录 A/B。
本页说明已落地的部分、证据类别和尚未实现的部分。**没有运行真实 API**，没有原生像素或物理音频证据。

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

## 尚未实现

- **主动提示的送达**：`trigger::Limiter`（硬过滤、2 次/小时、同因聚合、输入时延后、专注降权）已实现并测试，但 daemon 尚未接入。主动回合需要宿主侧新增协商能力（如 `cognition_notice_v1`）来显示不属于任何已发起回合的轻量卡片；现有宿主会把未知回合显示成 "Earlier turn"。下一步应同时改 jterm_core `companion_host` 与四终端。
- 目标表、证据化记忆、经验提炼与持久化世界事实（P2）。
- 工具网关与 function calling 循环（P3）；`operation` 生命周期目前只有纯逻辑。
- 语音认知委托（P4）。
- 用户可调的主动程度 / 表达风格 / 动作幅度选项，"为什么提醒我" 检查面板。
