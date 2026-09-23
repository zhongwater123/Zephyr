# Feature Dossiers

Feature Dossier 是跨组件或高风险用户功能的入口，负责保存产品应该表现出的行为、明确假设和带版本的验证状态。它不替代 ADR、源码、C4 或 Runtime View。

## 材料角色

| 类型 | 权威内容 |
| --- | --- |
| Feature Dossier | 产品应该提供的用户行为 |
| ADR | 长期架构边界及其取舍 |
| 源码与运行配置 | 当前实现事实 |
| C4、Runtime View、arc42 | 人对当前或拟议架构的解释 |
| 测试与实机记录 | 特定版本和环境已经证明的行为 |
| Assumption | 尚未确认但会影响设计或验收的判断 |

这些材料不能线性互相覆盖。发现冲突时先分类，再修改对应权威来源。

## MVP 契约边界

Feature Dossier 服务于当前 MVP，但其章节并不具有相同约束力：

- **MVP 契约**：`用户目标`、已确认的 `验收场景` 和 `明确不规定的实现`。它们描述当前迭代要验证的用户行为与边界。
- **上下文与证据**：`局部假设`、可选的`概念迭代记录`、`架构决策`链接、`当前实现入口`、`验证状态` 和 `澄清历史`。它们帮助判断与复核，但不能单独阻止一个更符合最新用户需求的实现。
- `specStatus=draft` 的 Dossier 全部为候选材料；`confirmed` 只表示其中的产品契约已有可追溯的用户确认，不代表当前实现、验收方法或技术方案被永久确认。

所有 Dossier 必须显式声明 `authority`：`mvp_contract` 表示当前可调整的验证契约，`hard_boundary` 仅用于安全、数据完整性或外部承诺边界，`reference` 表示背景材料。禁止依赖默认值猜测文档权威级别。

### 契约与机制防渗漏

`用户目标`和`验收场景`优先使用用户可观察结果、失败边界和允许的副作用，不把当前 API、句柄类型、类名、线程模型、动态编号或固定供应商格式名单写成产品契约。写入一个技术名词前先问：如果未来用另一种机制仍能提供相同行为，这个名词是否还必须存在？如果答案是否定的，把它移到 ADR、当前实现说明或绑定 revision 的证据。

- 动态 ID、错误码样例和第三方私有格式名称通常是诊断证据，不是稳定验收条件。
- 数据完整性契约描述“能否成为应用自有且可独立重建的数据”；具体用 `HGLOBAL`、文件、流还是平台对象实现由 ADR 和源码负责。
- 测试名称不得把未经验证的实现假设包装成产品结论。例如“未知格式必须失败”只有在“未知”本身就是确认的风险证明时才成立；否则测试应围绕可观察能力分类。
- Dossier 的`当前实现入口`和`验证状态`可以简述机制，但不能反向覆盖用户契约。

## 创建门槛

只有以下内容使用 Feature Dossier 和稳定 ID：

- 跨越多个组件的用户功能；
- 依赖 Windows、WebView2、硬件、第三方服务或手工验收的高风险行为；
- 失败会造成数据、副作用、安全或长期不可用的功能。

普通 UI 文案、局部算法和不改变边界的小修复不创建 Dossier。局部假设保存在功能文件内；只有跨功能假设增长到需要独立生命周期时才建立全局索引。

## 默认读取与写入预算

Dossier 是跨组件或高风险任务的单一产品入口，不是通往全部架构文档的必读索引。

- 普通局部修改不读取 Dossier，也不修改文档。
- 现有契约内的跨组件或高风险修改通常只读一份主 Dossier 的`用户目标`、`验收场景`、`明确不规定的实现`、尚未关闭的`局部假设`和`验证状态`。
- 只有组件责任、依赖、外部边界或关键时序发生变化，才额外打开一份相关 Current View；只有长期决策边界可能被改变或违反，才打开相关 ADR。
- `架构决策`、`当前实现入口`、证据和历史用于按需追踪，不要求开发 Agent 递归阅读。
- 普通任务默认不修改任何 Dossier。只有用户可观察契约改变、出现新的开放假设、目标环境结果使验证失效，或收口者升级验证状态时才修改。

如果一个普通任务在开始实现前需要阅读三份以上规范性材料，应先检查是否存在重复规定、组件映射过宽，或任务其实需要拆分；不得把文档数量当作审查充分性的替代品。

当一份 Dossier 的验收切片覆盖多个可独立失败、独立发布或独立验收的用户生命周期，导致任一局部修改都把大量无关切片标为可能过期时，应提出拆分，而不是继续增加组件和验收项。拆分以用户失败边界和验证闭环为依据，不按当前类或目录机械切割；迁移时保留旧验收 ID 的映射，避免为“整理文档”制造验证证据丢失。拆分本身是一次有成本的契约迁移，应由收口者在 clean revision 上执行，不在缺陷修复中顺手重排。

## 并行 Agent 权限

多个 Agent 可以并行分析；并行写入必须使用各自独立的 worktree，同一 checkout 只允许一个写入者。Agent 默认只交付未暂存、未提交的 workspace diff，不得把编辑授权扩大为暂存、提交、推送或 PR 授权。是否使用分支或 PR 不改变文档权限。开发 Agent 可以报告实现事实、追加实际执行过的证据，或按用户最新明确要求修改受影响的 MVP 契约，但不能仅凭自己完成实现或单元测试就把 `implementationReview.status` 升为 `conformant`、把 `validationStatus` 升为 `validated`，也不能替尚未由维护者集成到 clean revision 的工作声明无偏差。

验证和符合性升级由指定的集成/文档收口者完成。收口者只使用维护者已经集成的 clean revision，核对最终代码、验收切片、目标环境结果和未关闭偏差。普通缺陷先留在 workspace diff 和 Agent handoff，集成后进入维护者选择的 commit、task 或可选 Issue/PR；只有跨任务持续存在并会污染架构判断的偏差，才以稳定 Issue ID 回链到 Dossier 或 Current View。项目不创建每任务一张文档交付单。

## 元数据

Dossier 保留一个 JSON 元数据对象，使用同一份 [JSON Schema](feature-dossier.schema.json) 校验。现有文件继续使用 `---` 包围的前置 JSON；[智能成稿](smart-dictation.md)试用正文优先布局，将原 JSON 放在文末唯一的 `<details id="dossier-metadata">` 块中，块内使用 `json` 围栏。检查器兼容两种位置并拒绝重复或损坏的元数据；无需全量迁移，也不另建手工同步的摘要文件。

试点文件的快速入口只链接契约、开放假设和验证状态；追踪 JSON 与历史按需展开。位置调整不改变契约、验收 ID、证据或语义状态。

```markdown
---
{
  "schemaVersion": 3,
  "featureId": "FEAT-EXAMPLE",
  "authority": "mvp_contract",
  "specStatus": "draft",
  "implementationStatus": "not_started",
  "implementationReview": {
    "status": "unreviewed",
    "sourceRevision": "abcdef0",
    "worktreeState": "clean",
    "reviewedAt": "2026-08-27",
    "summary": "尚未开始实现复核",
    "knownDeviations": []
  },
  "validationStatus": "unverified",
  "components": ["frontend.features"],
  "decisions": [],
  "validationSlices": [
    { "id": "AC-EX-01", "components": ["frontend.features"], "requiredEvidence": ["automated"] }
  ],
  "evidence": [],
  "impactAssessments": []
}
---
```

状态含义：

- `specStatus`: `draft | confirmed | superseded`
- `authority`: `mvp_contract | hard_boundary | reference`（必填）
- `implementationStatus`: `not_started | in_progress | implemented | deprecated | superseded`
- `implementationReview.status`: `unreviewed | partial | conformant | deviating`
- `validationStatus`: `unverified | partial | validated | invalidated`
- 单条证据 `freshness`: `current | potentially_stale | stale | revalidated`

`validated` 只允许用于所有关键验收均有当前目标环境证据的功能。单元测试通过但缺少真实环境验证时使用 `partial`。

`implemented` 只表示当前实现已经过对应 revision 的源码符合性复核且没有登记中的实现偏差；它不表示目标环境已经验证。发现 Actor 绕行、部分提交、未实现契约或其他与 Accepted ADR/验收不一致的行为时，必须使用 `in_progress` 并在 `implementationReview.knownDeviations` 中列出。Accepted ADR 只表示决策已接受，不自动升级实现状态。

`confirmed` 不是作者自我声明。它必须包含 `confirmation.confirmedBy`、`confirmedAt` 和可追溯的 `sourceRef`；尚无确认来源时保持 `draft`。新增或实质修订的确认应引用可定位的任务 ID、Issue/PR 评论链接或批准记录，并简述确认范围。私有讨论使用内部标识即可，无需公开完整对话。既有模糊引用仅在影响当前判断时补齐；不要猜造链接、批量重置状态或全量补字段。

每个验收切片用 `requiredEvidence` 声明完成它真正需要的证据能力，例如 `automated`、`windows_webview2`、`runtime_hook`、`fault_injection`、`restart_persistence` 或 `external_app_interop`。证据用 `capabilities` 声明实际覆盖能力，并通过 `acceptanceCoverage` 对每个关联验收单独标记 `full` 或 `partial`；只有 `result=pass`、覆盖为 `full` 且新鲜度有效的能力才能完成验收。自动化证据还必须提供可追踪的 `testRefs`。`method=automated` 本身不能证明真实 WebView2 或 Windows Hook。

`validationStatus` 是作者声明；检查器还会根据证据 revision 之后传播到验收组件的源码变化计算 `effectiveFreshness`。声明为 `validated` 的功能若出现未处理的 `potentially_stale` 切片，结构检查和 CI 都会失败。

## 正文模板

每份 Dossier 包含以下必需章节，避免把产品规范和实现叙事混写。清单不强制排列顺序；智能成稿试点将验证状态提前，方便先定位未完成范围：

1. `用户目标`
2. `验收场景`
3. `明确不规定的实现`
4. `局部假设`
5. `架构决策`
6. `当前实现入口`
7. `验证状态`
8. `澄清历史`

`概念迭代记录`是可选章节，位于`局部假设`之后，用于保存不值得升级为 ADR、但如果删除就容易被重新提出的产品判断。它不属于 MVP 契约，不能覆盖已确认验收。其条目使用稳定的 `CI-<FEATURE>-NN` 标识和 `Open | Confirmed | Challenged | Rejected | Superseded` 状态，并写明当前结论、依据或下一次复核条件。

“当前实现入口”只列组件、源码入口和 Runtime View 链接，不复制完整时序。完整历史事故进入非规范性 Postmortem；普通产品方向的撤回和试验失败进入`概念迭代记录`，不为每次想法变化创建 ADR 或 Postmortem。

## 冲突矩阵

| 冲突 | 默认动作 |
| --- | --- |
| 用户确认 vs Feature Dossier | 最新明确需求直接更新 MVP 契约；只有含义不清或触及 `hard_boundary` 时暂停并确认影响 |
| Feature Dossier vs Accepted ADR | 重新评估；决策变化时新增 Superseding ADR，不改写历史 ADR |
| ADR vs 源码 | 分类为实现漂移或决策失效，分别修复实现或新增替代 ADR |
| 源码 vs C4 | 先核对规格和 ADR；若只是描述落后则更新 C4 |
| 验收标准 vs 运行证据 | 将验收标记失败，禁止声称完成，但不预判根因 |
| Assumption vs 用户反馈 | 同一范围内明确矛盾时 Rejected，范围不清时 Challenged |
| 测试通过 vs 实机失败 | 保留测试结论但标记覆盖不足，以实机失败否定完整验收声明 |

## 快速概念迭代

MVP 讨论中的想法先按权威级别分类，避免“说过”自动变成“已经确认”：

- 用户明确要求现在实现的可观察行为进入 MVP 契约和验收场景。
- 用户明确说“先讨论”、尚待比较或缺少结果定义的方案进入 `Open` 或 `Challenged` 的概念迭代记录。
- 已被用户否定、被目标环境结果推翻或与更新后的产品目标冲突的方案标记为 `Rejected`；不要删除，否则后续容易重复走回旧路。
- 被新方案替代但当时合理的判断标记为 `Superseded`，并链接替代条目或 ADR。
- 只有跨边界、长期、难以撤销的技术取舍才升级为 ADR。UI 文案、交互候选和模型策略试验通常不需要 ADR。

概念状态不等于实现状态：源码中已经存在的试验仍可能是 `Challenged`；自动化通过也不能把产品判断升级为 `Confirmed`。升级的依据必须与判断类型相符。

## 验证证据

证据按事件写入，而不是每个任务都写。只有以下情况需要新增或更新证据：准备升级验证状态、真实目标环境/人工质量/故障注入结果会改变完成判断、现有证据被新源码影响，或发布工件需要追溯。普通单元测试与 CI 结果保留在 commit/CI 或可选 PR；只有它承担某个验收切片的长期证明时才进入 Dossier。

进入 Dossier 的开发证据记录 source revision、worktree 状态、变更路径、环境和日期，并明确它证明的能力、范围和限制。发布级证据再增加 build ID 和 artifact SHA-256。

“暂时未复现”“看起来正常”或一次开发机冒烟是有价值的反馈信号，但缺少精确 revision、工件身份、场景矩阵、重复次数或判定方法时，不创建会参与状态计算的正式 evidence 对象。它可以进入`验证状态`的当前说明、任务摘要或可选 PR，并必须同时写出限制；只有信息补齐后才升级为结构化证据。反过来，任何真实崩溃、数据损坏或不可逆副作用即使缺少完整根因，也足以否定对应范围的完成声明，应记录为失败证据。

- `human_quality_eval`：对模型或生成结果进行有协议的人工质量评测。至少记录语料范围、对照基线、评审维度、评审者范围和主要失败类型；单纯“看起来不错”不构成该能力。
- `usability_observation`：让目标用户完成代表性任务，观察其是否理解控件、能否预测结果并完成操作。组件测试、快照和作者自评不能替代该能力。
- 两种能力可以由同一次研究产生，但证据必须分别说明输出质量与交互理解覆盖了什么。
- 对 LLM 功能，`automated` 通常只能证明协议、边界、兜底和回归样例，不自动证明结果“有用”“自然”或“比原文更好”。

影响分析不直接改写 Dossier。相关源码变化会使受影响切片的有效新鲜度变成 `potentially_stale`：

- 功能仍为 `partial` 或 `unverified` 时只报告，不妨碍继续开发；
- 功能声明为 `validated` 时会阻断门禁，直到补充重新验证证据；
- 如果评审确认变更不影响既有证据，可以提交绑定评估 revision、验收切片和理由的 `impactAssessment`。检查器会继续追踪该评估之后的源码变化，路径匹配不能自行作最终语义判决。
