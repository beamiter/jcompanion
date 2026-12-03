# Eva Responses API：先审阅、后付费的低成本验收

本工具复用 `jcompaniond`、`companion-openai` 的 Responses 请求/续接解析器、
`companion-cognition` 的提交校验及 daemon 的持久费用账本。
它不启动用户的桌面会话，不使用日常 profile，不读取已有记忆或终端内容。

**2026-12-03 的九仓发布候选已通过真实 Responses 验收。** 生产协调器 `e43eccee276a78a78f89191e99d5e945dd481687a1a7b6698017079c29ac5c06` 完成 6 次 HTTP 200 请求，涵盖普通文本、严格结构化输出和三次只读工具调用后的最终决策。四项联合校验全部通过，未知费用为零。按服务端返回的用量估算 USD 0.000667，本地预留累计 USD 0.011441，批准上限 USD 0.03。完整回执按 manifest SHA 保存在运行账户的本地状态目录中。[本次验收记录](evidence/eva-responses-2026-12-03.json)

**2026-12-01 真实 API 验收已通过。** 冻结候选 R2 的生产协调器
`f93f72d92a80ca64cdb568b310289ad97cc599f6b092f0dc28d9f5fecc399754` 以 `gpt-6-luna`
完成普通文本、严格结构化回复及四请求只读工具流程，共 6 次 HTTP 200。
本地账本估算 USD 0.000665，未知费用记账笔数为 0。联合校验器接受了文本、严格结构、工具和用量四项回执。
取消、多轮项目隔离、三个模型角色的延迟和原生图形启动使用另行限定的验收计划。
[本次真实运行报告](../../target/eva-closeout-hCXfB0/responses-approval-fd/run-report.json)

`prepare` 和 `verify` 在本地重算计划和请求指纹。这两个命令省略 API 凭据与网络调用。

已生成[本次完整请求审阅副本](evidence/responses-acceptance-review-2026-11-30.json)
和[离线验证记录](evidence/responses-acceptance-offline-2026-11-30.json)。
审阅副本包含全部固定请求数据，省略本机目录和网络策略指纹，不是可执行批准文件。

## 与历史记录的关系

`cognition-v2.md` 的早期各轮记录描述当时尚未运行真实 API。
最新 master 的 [11 月 30 日联合验收记录](evidence/eva-plan-2026-11-30.md)
已记载旧二进制的文本、严格 SSE、两请求工具 smoke、取消与连续对话结果。
其中一些原始报告保存在当时的 `target/` 运行目录，不包含在 Git 仓库中。
上方 12 月 1 日报告提供当前冻结二进制及四请求合成证据流程的独立记录。

## 官方模型与 API 核对

核对日期：2026-11-30。第一批固定使用 **`gpt-6-luna`**、Standard tier
（请求 `service_tier: "default"`）、`reasoning.effort: "none"`。
官方模型页列明 Responses、streaming、Structured Outputs 和 function calling 支持。
官方只列出 `gpt-6-luna` 这一模型/快照标识；工具不编造日期快照，也不承诺云端权重不变。
复跑时固定的是本地二进制、runner、配置、合成数据与请求构造，回执另存实际返回的模型标识。

| Standard 短上下文类别 | 美元 / 百万 token |
| --- | ---: |
| 普通输入 | 0.10 |
| 缓存读取 | 0.01 |
| 30 分钟缓存写入 | 0.125 |
| 12 小时缓存写入 | 0.25 |
| 输出（已包含 reasoning） | 0.50 |

内置价格表与上述价格一致。测试设置 `disable_prompt_cache: true`，实际 wire 字段为
`prompt_cache_options: {"mode":"explicit"}`，且无缓存断点；官方说明这种请求不创建或读取提示缓存。
预算仍按配置中最高输入类别保守预留。`store:false` 不代表零数据保留，服务方的数据政策仍适用。

兼容性约束：

- Responses 使用 `text.format.type: "json_schema"`；schema 内所有属性 required，业务可空字段接受 null，每层对象拒绝额外属性。
- 工具为严格 function schema，`parallel_tool_calls:false`；最后一轮 `tool_choice:"none"`。
- 无状态续接保留模型自己的 function_call 和对应 call_id，并用 `function_call_output` 返回合成工具数据。
- 适配器保留 encrypted reasoning 的续接能力，但本批 `reasoning:none` **不验收启用推理时的加密 reasoning 行为**。
- `max_output_tokens` 包括可见输出、推理和格式 token。refusal、incomplete、HTTP 错误、畸形数据或证据校验失败都使用例失败，不能以重试掩盖。

官方来源：

- [模型能力与基本价格](https://developers.openai.com/api/docs/models/gpt-6-luna)
- [缓存模式、分类与价格](https://developers.openai.com/api/docs/guides/prompt-caching)
- [严格结构化输出](https://developers.openai.com/api/docs/guides/structured-outputs?api-mode=responses)
- [函数调用与工具选择](https://developers.openai.com/api/docs/guides/function-calling)
- [推理用量和输出限制](https://developers.openai.com/api/docs/guides/reasoning)
- [token 计数与结构开销](https://developers.openai.com/api/docs/guides/token-counting)
- [API 数据使用政策](https://developers.openai.com/api/docs/guides/your-data)

## 批准的范围

| 用例 | 发送的数据与本地检查 | 请求数上限 |
| --- | --- | ---: |
| `text` | 固定合成问候；校验完整普通文本响应 | 1 |
| `grounded` | 固定项目、失败任务回执和合成项目记忆；严格 decision v2、证据引用及本地提交校验 | 1 |
| `tools` | 固定只读 `get_task_status`、`search_memory`、`list_goals` 的合成数据；最多三次工具调用后提交最终 decision v2 | 4 |
| 合计 | 只访问 `https://api.openai.com/v1/responses` | **6** |

本批默认累计本地预留上限为 **USD 0.03（30,000 微美元）**，
每次输出上限 **384 token**，每次请求正文不超过 **16,384 字节**，另预留 **2,048 token** 结构开销。
按全部六次请求均达到这个字节上限计算，总预留为 **USD 0.028818**。
`prepare --budget-micro-usd` 可降低上限，低于完整范围所需额度时会在发送前停止，不能声称全部用例已覆盖。

真实请求正文以 `manifest.json` 中 daemon 导出的 `initial_request` 为准。
动态续接无法提前知道模型生成的 call_id 等字节；manifest 同时展示允许返回的固定工具数据、
可回传的模型 item 类型、字节限制、输出限制与最多四次请求的规则。
新的外部输入、工具、模型或请求范围需要重新准备并批准 manifest。

本批没有取消探针、自动重试、后台主动调用、托管网络工具、音频、图片或外部业务数据。
四轮内提前给出最终答案、重复/越界工具调用或漏掉必要证据均按失败结束，不自动再购买一次机会。
工具用例用 `tool_choice` 固定三个函数的调用顺序，再禁止第四轮调用工具。
它验收函数协议、续接、证据提交与请求边界，不证明模型自主选择工具的能力。
工具与记忆数据是 **合成夹具**；真实记忆的保存、授权撤销、跨项目隔离由现有离线 IPC 合同另行验证。

## 准备与离线验证

Linux、Python 3.10+、已构建的 daemon，以及 live 阶段的 `/usr/bin/curl` 是运行前提。
无需 Python 第三方依赖或 OpenAI SDK。首次获取 Rust 依赖可能访问包源，后续本地测试可使用 `--offline`。

```sh
cargo build --release --locked -p jcompaniond
python3 -m unittest discover -s tests -p test_responses_acceptance.py -v
python3 scripts/eva-responses-acceptance.py prepare \
  --binary target/release/jcompaniond \
  --out target/eva-responses-approval
python3 scripts/eva-responses-acceptance.py verify \
  --plan target/eva-responses-approval
```

`prepare` 创建新的私有目录，冻结 daemon 副本与 manifest，并输出 manifest SHA-256。
manifest 绑定原计划目录和代理/TLS 策略指纹，有效期为 24 小时；复制到别处、换网络信任设置或过期都需要新计划。
`verify` 重算 runner/二进制/manifest 标识，并让同一 daemon 的 `--plan` 重新生成请求核对。
这些步骤不会走旧的“读取凭据后报告 available”路径。
新 `--plan` 在凭据解析之前退出；无效 fd 或环境中已有 key 都不会被读取或用来发请求。

默认代理策略为 `exact`，代理端口也必须保持不变。如果执行环境每次命令都重新分配本机代理端口，
可在 **prepare 时明确选择** `--proxy-policy managed-loopback`。这个选项只允许已经存在的、
不含凭据、路径、query 或 fragment 的字面量 loopback 代理地址更换端口；变量存在性、协议、
主机、`NO_PROXY`、CA 设置与证书内容仍绑定到计划。它不会删除或改写实际代理变量，
也不会尝试直连。manifest 会明确列出此项策略。

`live` 在验证计划时固定本次运行的完整网络指纹（包含当时实际端口），读取凭据后及每个付费用例前
重新核对，运行期间的变化仍被拒绝。普通 Linux 终端应保留默认 `exact` 策略。
本次执行环境已观察到临时 loopback 端口轮换，因此本次待批准计划使用 `managed-loopback`；
此前按 `exact` 准备的计划已失效，没有发出真实请求，也没有消费批准。

批准前应展示：模型、endpoint、完整初始请求、固定工具输出与动态续接规则、每请求输出上限、
最多请求数、累计预留上限、准确的 manifest SHA-256，以及离线测试结果。
**仅完成 prepare/verify，或曾批准历史探针，都不构成这次付费运行的批准。**

## 批准后的一次运行

只有用户明确批准展示的 manifest 后，才运行以下入口；此处只是操作说明。
`APPROVED_MANIFEST_SHA256` 是批准的 manifest 哈希，绝不是 key：

```sh
python3 scripts/eva-responses-acceptance.py live \
  --plan target/eva-responses-approval \
  --approve-manifest-sha256 APPROVED_MANIFEST_SHA256
```

runner 在验证批准、runner、二进制、请求计划、私有目录与凭据输入通道后，写入并同步一次性运行标记，
然后才允许从真实终端隐藏输入凭据，或从调用者指定的凭据 fd 接收。
重复执行已消费的计划会被拒绝；中断、失败或超时也不会自动恢复并继续消费额度。
确实需要重跑时，创建新计划并重新批准，先核对上次可能产生的费用。

凭据不会写入 provider.json、manifest、报告、命令行或子进程环境。
runner 使用带写入/增长/缩短/再封印限制的匿名 Linux memfd，权限 0600；daemon 按偏移读取，
在调用 curl 前设置 close-on-exec，curl 仅从 stdin 得到 Authorization。
交互输入关闭回显；禁止 core dump；不会寻找聊天记录、已有 key 文件或 Secret Service。
Python/Rust 仍需在进程内短暂持有凭据，本工具不宣称所有内存副本均能可靠擦除。
不要把 key 粘贴到聊天、参数、仓库或 shell 历史中。

## 费用、usage 与失败处理

每次发出请求前，daemon 持久化预留；runner 另按整个批准批次累计请求数和预留金额，
不因较低的实际结算、profile 切换或 UTC 日/月边界而自动补充本批额度。
下一请求将超限时拒绝发送。

本地预算依据完整请求字节数、额外结构开销余量、完整输出额度与已冻结费率计算。
这是一项**本地准入与累计预留上限**，不是 OpenAI 对服务端账单的硬封顶保证。
官方计数包含消息边界、角色与工具/schema 等结构开销；本工具不额外调用 input-token-count endpoint。
若 usage 超出预留，账本保留实际金额，并让验收停止，不能截断实际费用以伪装通过。

验收要求服务端明确返回 `service_tier:"default"`。缺失、null 或其他 tier 都不按已知 Standard 实付核销，保留预留并停止。
每个成功收到的 usage 必须满足：

```text
input_tokens + output_tokens = total_tokens
cache_read + cache_write_30m + cache_write_12h <= input_tokens
reasoning_tokens <= output_tokens             # 若服务端返回该明细
ordinary_input = input_tokens - cache_read - cache_write_30m - cache_write_12h
```

费用按互斥输入类别及总输出独立计算并向上取整到微美元；reasoning 已在 output 中，不重复收费。
runner 独立计算费用，逐请求对账，再核对 daemon 日/月总额、未结算预留和 unknown_billing。
可用且合理的 usage 即使伴随业务失败也照常结算。
已发出但没有可用 usage 的请求保留完整预留，标记 unknown_billing；只有确定未发送的请求释放。

报告保存响应 ID、返回模型、请求 hash、时间、HTTP 状态、token 分类、预留/结算和本地校验结果，
不保存 key、模型正文、原始错误正文或完整加密 reasoning。
没有 provider usage 不能声称知道最终实付金额。
本地 usage/费率/账本核对与组织账单核对是两个不同证据级别：
组织账单需随后在对应 API project 的用量/账单视图按时间、模型和响应记录核查；本工具不会索取管理级 key。

## 证据边界

离线通过说明请求构造、批准约束、凭据注入边界、预算和模拟回执处理符合测试。
它不证明账号有模型权限、真实网络/TLS 可用、服务端接受 schema、工具确实会按要求返回，
也不证明原生桌面呈现、语音、真实记忆授权或实际账单已经验收。
只有批准后报告中的逐项 live 证据才能改变相应用例状态。
