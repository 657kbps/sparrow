# 上下文压缩：独立摘要、近期尾部与有序分批

## 为什么不能只扩大 `summaryMaxTokens`

摘要的输入和输出仍然共享模型上下文。直接回放 coding-agent 的完整系统提示、历史推理和大工具输出，会把摘要的可用输出压到几百 token；推理和正文又共用输出额度。在此状态下，只翻倍 `max_tokens` 或提高配置不能创造上下文空间。

`core/model/summary.rs` 将压缩视为独立的辅助任务：

- 专用短 system prompt（`assets/compact-system-prompt.md`），不复用 coding-agent 指令或工具目录。
- 使用规范对话投影选取当前检查点和切点前的历史，再序列化成不具有执行语义的文本。工作目录、分支和带 baseline 的工作区切换以只读元数据放在相应历史边界，即使该边界同时更新了系统指令也不丢失来源；元数据与下一条观察一起分批。
- 摘要只覆盖切点前的历史；切点后的近期 user/assistant/tool 原始消息保留在 transcript 中，不从摘要重建。切点固定在 user 消息边界，因此不会切开工具调用组。
- 保留用户文本、assistant 可见结论、调用 ID/名称/参数、工具结果及错误状态；不发送历史思考、签名、加密状态或图片负载。图片以省略标记表示，原会话不变。
- 工具结果的文本和结构化 JSON 共用约 512-token（2048 字节）内容预算，保留头尾并显式标记截断。工具参数和用户文本不会用这个预算截断。
- 不修改选中的模型或思考等级，不把辅助请求 usage 当成主会话的实测 usage。

## 放不下时：分批，而不是跳过历史

1. 以当前模型的最大输出为硬上限，以 `summaryMaxTokens` 为初始输出目标。
2. 按摘要请求自身的输入估算剩余空间，保留既有 4096-token 安全余量。输出目标与必须预留的空间分开：先检查只含 system prompt、旧摘要和摘要提示的容量；如果目标达到或超过这一容量，就将预留量限制到该容量的一半，为新历史分配空间，避免向不可达目标反复拆分。实际生成仍可使用当前请求的完整可用输出容量，不扩大上下文上限。若输入仍挤占这个可行的预留量，才把后缀移入待处理队列。
3. 当前批次生成完整、非空摘要后，把它作为 `previous-summary` 与下一批新历史一起汇总，并沿用这次实际成功的输出预算，而不是保留更大的不可达目标。顺序不变；后缀始终待处理，不会因为容量不足而直接删除。
4. 单条过长记录按 UTF-8 边界分片，并标记为同一记录的延续。这里处理的是纯文本资料，不会制造半个可执行工具调用。
5. 输出截断时先在当前容量内扩大预算；若瓶颈是剩余上下文，再缩小当前批次并排队保留后缀。截断输出绝不作为下一批的摘要。
6. 供应商报告输入超限时采用相同的分批机制。每个完整尝试最多 8 次输入超限恢复、64 次模型调用，并继续受服务层总超时与取消约束。
7. 如果最小片段仍放不下、真实输出上限仍不足、任一批失败或被取消，整个尝试失败。中间摘要只在局部内存中存在，不会提前安装为检查点。

服务层继续采用不可变快照、来源/内容修订校验和持久化后原子安装。最终 checkpoint 的 replacement 只含摘要；切点后的近期原始消息留在会话中，`first_kept` 指向切点。近期尾部由 `compaction.keepRecentTokens` 限制，并额外限制在有效窗口的三分之一以内；设为 0 表示摘要全部活动历史。若整个活动历史都放得进尾部预算，则仍摘要全部历史，避免产生“摘要 + 原文”重复上下文。原会话、完整 transcript 和附件不变，回退语义不变。

摘要本身仍是有损的：分批保证历史片段会被处理，不保证模型能逐字保留全部语义。工具输出也有明确的有损预算。对精确日志/大文件应回查原始会话或文件。调低 `compaction.autoCompactTokenLimit`、避免工具返回无界输出仍然有价值。极小的上下文窗口或过低的模型最大输出不一定能完成摘要，不能通过虚增模型窗口绕过限制。

## 上游实现核对

以下是核对时的固定提交，不把随时变化的 `main` 当作长期行为合同。

### pi agent

提交：[`6c384aa30f619d7b28963f2bab24d8dacbe73cb6`](https://github.com/badlogic/pi-mono/tree/6c384aa30f619d7b28963f2bab24d8dacbe73cb6)（仓库现重定向至 earendil-works/pi）。

- [`compaction.ts`](https://github.com/badlogic/pi-mono/blob/6c384aa30f619d7b28963f2bab24d8dacbe73cb6/packages/coding-agent/src/core/compaction/compaction.ts)：默认 `reserveTokens=16384`、`keepRecentTokens=20000`；按安全切点保留近期原始消息。切在轮次内部时，可分别总结完整历史和该轮前缀。
- `buildSummarizationContext` 使用独立 system prompt 与一条文本 user prompt；`previousSummary` 单独输入，做增量更新。
- 当前版本生成摘要已不再拿 `reserveTokens` 当输出上限，而是使用模型输出限制；思考等级沿用调用方设置。`length` 响应明确视为失败，不保存为检查点。
- [`utils.ts`](https://github.com/badlogic/pi-mono/blob/6c384aa30f619d7b28963f2bab24d8dacbe73cb6/packages/coding-agent/src/core/compaction/utils.ts)：序列化不含历史思考，单条工具结果截到 2000 字符并带标记。

Sparrow 现在也保留近期原始尾部，但实现更简单：只在 user 边界切分，不实现 pi 的 split-turn 前缀摘要；checkpoint replacement 只含摘要，不把尾部复制进 replacement；摘要仍按顺序分批。这样既保留近期工具结果和 assistant 结论，又不改变工具调用组完整性或原子安装语义。

### Codex CLI

提交：[`c587d6e54cb1e4013bf0cf9ea769edde48a23a1e`](https://github.com/openai/codex/tree/c587d6e54cb1e4013bf0cf9ea769edde48a23a1e)。

- [`openai_models.rs`](https://github.com/openai/codex/blob/c587d6e54cb1e4013bf0cf9ea769edde48a23a1e/codex-rs/protocol/src/openai_models.rs)：默认自动阈值为窗口 90%，有效窗口比例为 95%，但实际触发还受运行时配置和阶段策略影响。
- [`compact.rs`](https://github.com/openai/codex/blob/c587d6e54cb1e4013bf0cf9ea769edde48a23a1e/codex-rs/core/src/compact.rs)：本地方案沿用原生历史，未提供可执行工具目录；输入超限时移除最早历史项重试；`ResponseIncomplete` 直接失败。成功后替换为约 20000-token 用户文本和摘要，并重建当前初始上下文。
- [`session/turn.rs`](https://github.com/openai/codex/blob/c587d6e54cb1e4013bf0cf9ea769edde48a23a1e/codex-rs/core/src/session/turn.rs)：根据供应商 `remote_compaction` 能力区分本地与 V2 服务端方案，不是对任意 OpenAI-compatible 服务都启用原生压缩。
- [`compact_remote_v2.rs`](https://github.com/openai/codex/blob/c587d6e54cb1e4013bf0cf9ea769edde48a23a1e/codex-rs/core/src/compact_remote_v2.rs)、[`session/async_compaction.rs`](https://github.com/openai/codex/blob/c587d6e54cb1e4013bf0cf9ea769edde48a23a1e/codex-rs/core/src/session/async_compaction.rs)：V2 使用专用服务端压缩能力和原生压缩结果；满足功能开关和能力条件时可以预先在后台生成，再验证版本后采用。

Sparrow 仍通过 Rig 的普通模型生成实现可移植的明文检查点，不臆造远程压缩协议或把供应商私有压缩结果持久化为通用摘要。异步预压缩能降低等待，但不能替代正确的输入/输出预算；它还需要额外处理并发快照、取消、计费和失效，暂不引入。
