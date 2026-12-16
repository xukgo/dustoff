---
baseline_source: ai-eng-handbook
baseline_version: v1.0.6
synced_at: 2026-12-16
---

# 分域精细判断与归属规则手册（v1.0.6）

> **配套总纲**：[guide-lines.md](guide-lines.md)（顶层定位、四类生命周期模型、8 大一级域全景与动态膨胀治理）。
>
> **本文定位**：为 AI Agent 与工程师提供**可客观判定的写时路由规则与审时裁决标准**——解决“拿到一条信息到底写不写、写进哪个域、哪些域要联动同步、审查旧文档时如何无损拆解归位”。
>
> **规范强度**：`必须 / 禁止` 为硬约束（条件生效者写明前提）；`默认 / 优先 / 建议` 为正常可适配做法；示例不独立增加强制要求。

---

## 1. 写前四问决策树（Write-Time Routing Gate）

每当产生一条新结论、新事实、新限制、新踩坑、新决策或新测试结果，Agent 在动笔改文档前**必须顺序通过以下 4 关**：

```text
[收到一条新信息]
  │
  ├─ Q1. 它值得进入仓内 docs/ 吗？
  │     ├─ 属于一次性提示词 / 审查工作流 / 多 Agent 运行时团队调度协议？
  │     │     └─ 禁止入仓 → 归仓外组织/工具侧
  │     ├─ 属于跨项目通用的文档、语言工程规范或协作方式基线（需随仓版本锁定）？
  │     │     └─ 不混入业务域 → 统一锁定于 docs/governance/（只读快照，仅显式同步升级时整份更新）
  │     ├─ 属于单次局部实现细节、普通改名、无行为变化的依赖小版本同步、一次性排错过程？
  │     │     └─ 不入 docs/（或仅更新 state.md 当前值）→ 交给 Git Commit / PR 描述 / 代码注释
  │     └─ 是本仓长期有效契约/约束/避坑、当前现行状态、重大决策依据，或跨文件任务计划？ → 进入 Q2
  │
  ├─ Q2. 它属于哪一类生命周期？（禁止将不同寿命混入同一文件）
  │     ├─ “应该是什么样”（长期规则/契约/策略/环境） ──▶ Living Spec
  │     ├─ “现在是什么样”（当前身份/阻塞/实测快照/基线） ──▶ Living State
  │     ├─ “当年为何这样选、否决了什么” ───────────────▶ Append-Only History
  │     └─ “本次跨文件任务怎么干与断点接力” ───────────▶ Ephemeral Plan
  │
  ├─ Q3. 谁是它的唯一权威真源（SSOT）？
  │     └─ 查第 2 章《高频灰色边界裁决表》+ 第 3 章《逐域 6 要素判定卡》确定唯一归属文件
  │
  └─ Q4. 改动真源后，有哪些关联域必须联动同步？
        └─ 查第 4 章《研发事件 → 文档联动路由矩阵》，仅在关联域更新摘要或链接，严禁双份复制正文
```

---

## 2. 高频灰色边界裁决表（13 大易写串场景）

实战中绝大多数文档混乱都集中在以下 13 个灰色地带。发生犹豫时，直接按表裁决：

| # | 灰色场景（典型困扰） | 唯一权威真源（完整规则写这里） | 关联域只写什么（摘要 + 链接） | 典型错误反例（禁止） |
| :--- | :--- | :--- | :--- | :--- |
| **B1** | **上游缺陷导致本产品不支持某功能**<br>（例：某上游库不支持分片订阅，导致本库暂不提供该能力） | • **本产品支不支持该能力**：`docs/design/requirements.md`（范围与限制）<br>• **上游库具体行为与消费约束**：`docs/engineering/dependencies/<pkg>.md`<br>• **是否决定暂缓及否决的替代方案**：`docs/adr/`（如“暂缓并保留依赖版本，否决自研 patch”） | • `docs/state.md`：在“已知产品与验证限制”用 1～2 行概括当前状态 + 链接上述真源<br>• `docs/testing/traceability.md`：关联复现该上游缺陷的 qualification 用例入口 | 在 `requirements.md`、`dependencies/`、`state.md` 三处各粘贴一遍完整技术复现原理与上游版本号 |
| **B2** | **模块依赖 vs 内部并发/接缝 vs 物理头隔离 vs 编译器/库深坑**<br>（例：串行化锁设计、头文件包含边界、GCC 13 协程 ICE、Catch2 宏坑） | • **模块分层与跨模块依赖方向**：`docs/design/architecture.md`<br>• **长期内部并发/同步点/依赖接缝**：`docs/design/internal-structure.md`<br>• **头文件/源码/命名空间物理隔离**：`docs/engineering/coding-guidelines.md`<br>• **编译器 ICE、测试宏坑、三方库陷阱**：`docs/engineering/pitfalls.md` | • `design/architecture.md` 索引到 `internal-structure.md`<br>• 若某深坑已被 CI/编译期拦截，从 `pitfalls.md` 消融并让报错回指对应规则 | 把 GCC 13 协程花括号 ICE 和 Catch2 宏坑写进 `design/internal-structure.md`；或把物理头包含规则重复抄在 3 份文档里 |
| **B3** | **验收场景 vs 测试策略 vs 追踪矩阵 vs 里程碑报告**<br>（例：新增边界条件、补一条集成测试、跑完一轮全量发布验证） | • **测什么产品行为（条件→动作→预期）**：`docs/design/verification.md`<br>• **怎么分层测（U/Q/I/R 规则、注入与资格门）**：`docs/testing/strategy.md`<br>• **映射表 + 当前源码实测快照 + 覆盖缺口**：`docs/testing/traceability.md`<br>• **发版/资格里程碑总结**：`docs/testing/reports/<milestone>/` | • `docs/state.md`：仅留当前发布资格结论一句话 + 链接 `traceability.md`<br>• 日常原始测试日志、JUnit/覆盖率 HTML 放 `.gitignore + .aiignore` 目录 | 在 `design/verification.md` 末尾追加“2026-11-16 实测 30/30 PASS”；或在 `traceability.md` 堆叠 5 轮旧批次执行记录 |
| **B4** | **决策进 `docs/adr/` vs 直接写 `docs/design/` vs 只留 Git / `plans/`**<br>（例：每次讨论出一条结论到底要不要编 ADR 号） | • **存在实质取舍 + 有被否决替代方案 + 未来易被 AI 翻案**：`docs/adr/`（**默认优先按领域分桶入 `topics/<domain>.md`，重大横切决策独立成页 `ADR-NNN-<slug>.md`**）<br>• **无争议常规结论/参数确定**：直接原地写进 `docs/design/<topic>.md`（必要时括号附一句简短理由）<br>• **无行为变化的依赖同步、阶段切换、纯重构/改名**：仅留 Git Commit<br>• **未收敛的开放问题**：挂受影响 `design/` 主题或 `plans/active/` | • `design/<topic>.md` 写现行有效结论，必要时括号标注 `(ADR-NNN)` 指向依据<br>• `adr/` 只写取舍与否决项，**不复制设计规格正文** | 为“同步 dep 0.2.3（不改 API）”“进入 L3”“整理文档命名”分配 ADR 编号；或把 200 条细决策塞进一个 3,000 行单文件 |
| **B5** | **构建约束政策 vs 易变版本号/Revision vs 当前发布身份**<br>（例：Conan 离线消费政策 vs `dep/0.3.0#hash`） | • **稳定政策**（工具链最低基线、构建开关、并行度、离线解析原则、发布资格门禁）：`docs/engineering/build-and-release.md`<br>• **精确版本/Revision/产物 ID**：构建配置/锁文件真源 + `docs/state.md`（及 `traceability.md` 实测身份表） | • `build-and-release.md` 只写政策与链接，不硬编码频繁变动的 revision hash | 每次升级依赖都要改 4 个设计/工程文档里的精确版本号和 `#revision` |
| **B6** | **受控锁定基线 vs 工程专属绑定 vs 开发 SOP vs 项目 Skill vs 仓外提示词**<br>（例：通用文档/语言基线、本仓命名绑定、新增模块流程、脚手架、建档提示词） | • **动作型提示词 / 审查工作流 / 运行时团队调度协议**：仓外组织/工具侧（禁止入仓）<br>• **随仓版本锁定的通用文档/语言规范基线与协作方式基线（如协同设计协议）**：`docs/governance/`（只读快照，附版本锚点）<br>• **本仓专属规则绑定、适用范围、已知差距与例外**：`docs/engineering/coding-guidelines.md`<br>• **本仓少量声明式跨文件操作步骤**：`docs/engineering/sop-<topic>.md`<br>• **本仓高频重复、可附带脚本/模板的工作流**：项目级 `.agents/skills/*/SKILL.md` | • `coding-guidelines.md` 顶部链接 `docs/governance/` 锁定基线，只展开本仓绑定、差距与例外 | 把建档提示词或团队协作协议塞进项目仓；或在 `coding-guidelines.md` 中直接混写 300 行通用语言模板；或在日常业务 PR 中私自篡改 `docs/governance/` 基线 |
| **B7** | **临时变更计划（`plans/`）vs 长期规范（`design/` / `engineering/`）**<br>（例：跨文件大重构的执行步骤、接口草案、阶段进度） | • **进行中的实施步骤、草案与跨会话断点接力**：`docs/plans/active/<TASK-ID>-<slug>.md`<br>• **任务合入后的长期行为/架构/接口结论**：原地沉淀进 `docs/design/`、`docs/engineering/`、`docs/adr/`、`docs/testing/traceability.md` | • `docs/state.md` 的“活动任务”可短链当前 `active/` 计划；**任务收尾删除计划后同步清空该条** | 任务早已合入，但 `design/implementation-plan.md` 还留着 P1～P7 进度流水；或长期规范反向链接临时计划 |
| **B8** | **`AGENTS.md` 文档治理约束 vs 项目自定义规则**<br>（例：某项目在 `AGENTS.md` 里写了自有的代码风格偏好、业务术语或环境技巧） | • **本规范只管 `AGENTS.md` 中的文档控制平面职责**（文档路由精简、不抄正文、有效相对路径、不把外置提示词当项目规则、同步/冲突/防幻觉条款）<br>• **其余项目自定义内容**：完全由各项目自主决定 | • 工具薄适配层（`CLAUDE.md`、`.cursor/rules/`）只做 `@AGENTS.md` 引用 + 工具专属配置 | 审查时以“不符合固定章节模板”或机械卡整文件行数，强行删改项目在 `AGENTS.md` 中自行维护的非文档类规则 |
| **B9** | **对外支持范围/兼容政策 vs 工程工具链与交付形态**<br>（例：“开发阶段允许破坏性修改”“支持 Redis 6.0–8.10” vs “GCC 13+ / 静态库 Conan 包”） | • **产品级支持范围与兼容政策**（服务端/协议版本、API/ABI 兼容承诺、是否允许破坏性修改）：`docs/design/requirements.md`（或 `api-contract.md` 兼容节）<br>• **工程工具链与交付约束**（编译器/构建系统、库形态、消费目标、打包校验）：`docs/engineering/build-and-release.md` | • 两处通过相对链接互相引用；`docs/state.md` 顶部仅 1 句标明当前所处开发阶段 + 链接 | 在 `design/build-and-integration.md`、`design/requirements.md` 与 `engineering/build-and-release.md` 三处各维护一份支持矩阵与兼容政策 |
| **B10** | **机器可读契约 / 自动生成清单 vs 人类设计文档**<br>（例：`contracts/*.proto`、OpenAPI、459 条命令 `manifest.json`、生成头文件） | • **精确字段列表、枚举全集、wire schema、数据表计数**：代码 / IDL（`contracts/`）/ manifest 为唯一机器真源<br>• **语义规则、不变量、前置条件、错误含义与演化边界**：`docs/design/api-contract.md`（及对应领域主题） | • `docs/design/` 提供机器真源文件路径与校验命令，不逐项抄表 | 把几百个字段或几百条命令清单手工抄成 Markdown 巨表，导致每次代码/数据更新必然漂移 |
| **B11** | **已废弃兼容接口 & 存量 Legacy 豁免区**<br>（例：某旧 API 标为 deprecated 暂留 2 个版本；某老模块存在历史循环依赖暂不重构） | • **对外已废弃接口及移除窗口**：`docs/design/api-contract.md`（废弃节）<br>• **内部历史豁免区（禁止无关任务顺手重构）**：`docs/design/architecture.md`（Legacy 豁免清单）+ `docs/engineering/coding-guidelines.md`（规则适用范围表） | • `AGENTS.md` 可按需简短提醒 Legacy 禁区位置 + 链接 | 把 Legacy 豁免区散写在 `pitfalls.md` 或 `state.md`；或未标适用范围导致 AI 把新规则套到老代码上顺手大改 |
| **B12** | **根目录 `README.md` 与 `CHANGELOG.md` 边界**<br>（例：`README.md` 写了项目简介和构建命令；发版后需要写面向用户的历史版本变更说明） | • **人类首屏门面（定位、极简快速上手/常用构建命令、导航链接）**：根 `README.md`<br>• **面向人的历史发版变更摘要**：根 `CHANGELOG.md`（或平台 Release Notes）<br>• **内部设计/构建/状态权威真源**：仍归 `docs/design/`、`docs/engineering/`、`docs/state.md` | • `README.md` 仅放首屏摘要与指向 `docs/user-guide/` 或 `docs/design/` 的链接，**不因含极简构建命令被误判为双份违规** | 把长篇内部架构或完整工程规范塞进 `README.md`；或把面向人的多版本历史发布流水塞进 `docs/state.md` / `docs/adr/` |
| **B13** | **Monorepo 根 `docs/` vs 子模块 `modules/<mod>/docs/`**<br>（例：多模块仓库中某份设计或踩坑该放顶层还是放子模块） | • **影响 ≥2 个模块、涉及跨模块依赖矩阵或触碰 `contracts/`**：根 `docs/`<br>• **完全在单模块内部闭合、重写内部不影响其他模块的设计或局部踩坑**：`modules/<mod>/docs/` | • 根 `docs/design/architecture.md` 仅索引子模块职责与合法依赖方向，不展开子模块内部实现 | 把单模块内部私有设计全堆进根 `docs/` 拖慢全局检索；或把跨模块公共契约藏在某个子模块内部 |

---

## 3. 逐域 6 要素精细判定卡

以下判定卡同时作为**写时准入标准**与**审时合规判据**。

---

### 3.1 `AGENTS.md`（仅约束文档控制平面职责，不干涉项目自定义内容）

> **边界声明**：各项目 `AGENTS.md` 差异很大。本规范**仅对以下与“文档和上下文治理”直接相关的职责提出硬约束**；项目自行添加的其他业务规则、工具提示、环境约定或自定义章节结构，只要不违背热记忆预算且不与权威文档矛盾，**一律不强制改写或删除**。

1. **准入标准（文档治理职责内）**：
   - `任务类型 → docs/ 权威入口` 的精简路由表（每条写明文档职责与阅读时机）；
   - 简短的文档同步规则、三方冲突回报规则（设计/工程/代码冲突时不静默择一）与防幻觉提醒（区分已确认/观察/候选/未验证，不轻信历史测试快照）；
   - 存在多级 `AGENTS.md` 时，写清嵌套优先级与根红线不可覆写；
   - 工具薄适配层（`CLAUDE.md` 等）仅引用 `AGENTS.md` 并补充工具专属项。
2. **排除红线（文档治理职责内）**：
   - 禁止在 `AGENTS.md` 中大段复制 `docs/design/` 或 `docs/engineering/` 的规则正文；
   - 禁止引用不存在的文件路径，或将仓外提示词页面、运行时团队协作协议写为项目约束；
   - 禁止要求 Agent 每次会话默认加载全部 `docs/`、全部历史 `docs/adr/` 或全文加载 `docs/governance/`（`docs/governance/` 仅在新增文档、文档归位或规范升级路由中按需触发；协作方式基线按它写明的场景触发，如协同设计协议在设计讨论时必读）。
3. **写法与预算判据**：
   - `AGENTS.md` 中属于“文档路由与规范指引”的段落保持精简（建议 ≤50 行），不复制 `docs/` 正文；整文件建议控制在 100～200 行（超 200 行仅作**软告警**，不机械阻断项目合法自有规则）；
   - 所有指向本仓文档的链接必须使用相对于仓库根的 Markdown 相对路径。
4. **生命周期更新动作**：
   - 仅在 `docs/` 一级域新增/迁移、入口路径变更、关键路由职责调整或入口级协作红线变更时原地更新；普通设计细节修订**不触发** `AGENTS.md` 修改。
5. **联动同步清单**：
   - 当 `docs/design/` 新增核心入口、`docs/engineering/pitfalls.md` 升级为 `pitfalls/` 目录、或子模块新增局部 `AGENTS.md` 时，必须同步检查根 `AGENTS.md` 路由表。
6. **膨胀与健康体检信号**：
   - 整文件超过 200 行触发软告警 → 优先检查是否混入了应下沉到 `docs/` 的长篇契约正文、应下沉为项目 `SKILL.md` 的冗长步骤，或已被 Formatter/Linter 接管的格式细则；项目合法的自有非文档规则不受强制删减。

---

### 3.2 `docs/design/`（产品与架构设计域 — Living Spec）

1. **准入标准（Must Enter）**：
   - 回答“**系统应该做什么、边界在哪、如何运转、对外承诺什么、怎么算验收通过**”的长期有效内容：
     - `index.md`（总览、设计覆盖边界、核心概念、主题导航、按任务阅读路径、规则归属表；已启用 `docs/state.md` 后，易变的当前源码基线、过程状态与待验证依赖假设清单单源收口于 `state.md`，`index.md` 仅留规则说明与链接，不双份维护）；
     - `requirements.md`（目标、场景、能力边界、明确非目标、外部协作边界、硬约束）；
     - `architecture.md`（模块分层、二维依赖矩阵、状态/资源总归属、Legacy 豁免区）；
     - `api-contract.md`（公开入口、输入输出、默认值、有效范围、前置/后置条件、结果与错误语义、兼容承诺）；
     - `verification.md`（按“条件—动作—预期结果”从已确认设计推导的验收规格）；
     - 按需平铺的横切视图（`concurrency-and-lifecycle.md`、`memory-and-ownership.md`、`data-flows.md`、`result-and-error-model.md`、`internal-structure.md`）；
     - 从项目真实能力推导的专属机制主题（`<capability>.md`）。
2. **排除红线与典型误判（Must Reject）**：
   - ❌ 单次测试执行日期、用例通过计数、CI 输出或本地日志路径（→ 归 `docs/testing/traceability.md` 或 `.aiignore`）；
   - ❌ 施工批次进度、P1～P7 阶段计划、一次性迁移 checklist（→ 归 `docs/plans/active/`，完结删除）；
   - ❌ 编译器缺陷、测试框架宏坑、特定工具链故障排查（→ 归 `docs/engineering/pitfalls.md`）；
   - ❌ 精确且频繁变动的依赖 revision hash 或发布产物摘要（→ 归构建真源 + `docs/state.md`）；
   - ❌ 逐行翻译源码、粘贴大段实现、或按 class/源码目录/build target 一一机械建文件；
   - ❌ 把“观察到的偶然实现行为”未经确认写成永久契约；
   - ❌ 在 `docs/design/` 下再建 `architecture/` 三级子目录。
3. **写法与拆分粒度判据**：
   - 小项目可将基础内容合并在 `index.md` 或 2～3 个文件中，不建空文件；
   - 一项核心能力具备独立的行为规则、状态机或失败恢复契约，且可独立修改时，才拆出独立 `<capability>.md`；
   - 每个核心主题顶部附 3 行 `Scope / Not Covered / Source of Truth` 锚点元数据；
   - **稳定标题与分期护栏分离**：Living Spec 的标题（决定 GFM 锚点）严禁附加临时阶段后缀（如 `（Phase 2）`、`（MVP）`、`（一期）`），防止锚点随阶段演进扩散污染交叉引用与历史 ADR；多阶段推进前确需保留防越界的分期范围说明时，写入正文或表格列，待对应 `plans/active/` 验收删除时原地清理；
   - 拓扑、依赖与流程优先采用 ASCII 树、二维矩阵与 Mermaid 图；
   - 明确区分内容状态：已确认契约、实现观察（带日期/commit/配置基线）、候选方案、差异/疑似缺陷、待确认问题。
4. **生命周期更新动作**：
   - **按主题原地覆写**，始终只表达当前有效语义；
   - 禁止在文件首尾按迭代批次、审查编号或依赖小版本追加补丁节；
   - 设计修订使早先关联章节失效时，立即在受影响段落标明“本次修订后待重新确认”，不把过期描述继续呈现为有效契约；已回答的问题直接移除。
5. **联动同步清单（Ripple Checklist）**：
   - 修改 `api-contract.md` 或 `<capability>.md` → 必查 `docs/design/verification.md`（同步验收场景）、`docs/testing/traceability.md`（核对映射是否失效）、`docs/user-guide/`（若对外交付）；
   - 做出重大取舍或推翻旧契约 → 同步记入 `docs/adr/`；
   - 新增/拆分/合并设计主题 → 必更新 `docs/design/index.md` 导航与规则归属表，必要时更新 `AGENTS.md` 路由。
6. **膨胀与健康体检信号**：
   - 单份主题超过 **400～500 行且跨越 ≥2 个独立可变职责** → 先清理代码抄写、过时免责句与混入的工程坑，若仍超载则在 `docs/design/` 下水平拆出平级主题（高度内聚的单一深度主题不机械强拆）。

---

### 3.3 `docs/engineering/`（工程、构建、集成与避坑域 — Living Spec）

1. **准入标准（Must Enter）**：
   - 回答“**本项目怎么组织代码、怎么构建交付、怎么消费上游依赖、有哪些跨文件工程操作与高隐蔽性踩坑**”：
     - `coding-guidelines.md`：对 `docs/governance/` 中锁定语言规范基线的**本仓专属绑定**（包/目标/命名空间/目录/头包含边界映射）、每条规则的当前适用范围（全仓已满足 / 仅限新增修改 / 待整改）、已知符合性差距与已批准例外（含重评条件）；
     - `build-and-release.md`：工具链与平台基线、构建开关、有界并行度、依赖解析与离线构建政策、打包与安装消费验证、发布资格检查项；
     - `dependencies/<upstream-pkg>.md`：本仓对上游独立包的消费边界、包含/链接约束、类型/错误映射责任与关键假设；
     - `pitfalls.md`（超载升级为 `pitfalls/`）：高隐蔽性深坑（报错现象 → 常见误判 → 真实根因 → 正确解法；速查表或摘要行写现行解法，不只写最早的临时绕法）；
     - `sop-<topic>.md`：少量需人工/AI 理解的声明式跨文件工程操作链路。
2. **排除红线与典型误判（Must Reject）**：
   - ❌ 在 `coding-guidelines.md` 中直接复制 300 行通用语言模板正文（通用基线如需随仓锁定，应整份放入 `docs/governance/`），或把仓外建档提示词、审查协议、运行时团队协作协议放入本域；
   - ❌ 复制上游独立包的完整公开 API、重载列表或把上游小版本升级说明堆成补丁节；
   - ❌ 编写跨仓相对路径链接（如 `../../../other-repo/...` → 必须改为“包名 + 契约主题/接口名”纯文字引用）；
   - ❌ 定义或私自修改产品行为语义（产品行为归 `docs/design/`）；
   - ❌ 高度机械化、带脚本模板的高频重复流程（→ 升格为项目级 `.agents/skills/*/SKILL.md`）；
   - ❌ 已被编译器/Linter/CI 确定性拦死的旧坑继续长期占着 `pitfalls.md`。
3. **写法与拆分粒度判据**：
   - 内部默认平铺，不为一两个文件建子目录；仅多仓/强外部依赖时建 `dependencies/`，SOP ≥3 份时才可收进 `guides/`；
   - 严格区分硬约束（`必须/禁止` + 触发条件）与默认约定（`默认/优先/建议`，允许正常适配不机械判违规）；
   - `pitfalls.md` 按 **“报错现象（Symptom）→ 常见误判 → 真实根因 → 正确解法（含防复发门禁或归位去向）”** 记录；并行分支开发期间避免直接争抢修改共享的 `pitfalls.md`，优先在 PR 收尾前追加或按分片写入。
4. **生命周期更新动作**：
   - 原地覆写，不追加批次流水；
   - 上游依赖升级改变消费边界时，直接原地更新 `dependencies/<pkg>.md` 对应边界节；仅版本号变化不改消费边界时，**不修改** `dependencies/<pkg>.md` 和 `build-and-release.md`。
5. **联动同步清单（Ripple Checklist）**：
   - 变更构建目标、物理依赖或公共头导出 → 必查 `docs/design/architecture.md`（依赖矩阵）、`AGENTS.md`（若构建/快测命令变化）；
   - 规则适用范围从“待整改”变为“全仓已满足”或新增例外 → 同步更新 `coding-guidelines.md` 差距/例外表，重大架构级例外记入 `docs/adr/`。
6. **膨胀与健康体检信号**：
   - `pitfalls.md` 超过 **300 行或 >20 条** → 强制执行 [guide-lines.md 第 6.2 节](guide-lines.md#62-第二步消融优先于拆分distill-before-split-四级漏斗) **四级消融漏斗**（下沉硬门禁 → 升格归位 → 淘汰过时 → 按正交问题域分片为 `pitfalls/` + ≤100 行症状速查 `index.md`，严禁按时间/序号切片）。

---

### 3.4 `docs/testing/`（测试策略、设施、追踪与报告域 — Spec + State + History）

> **核心分界**：`docs/design/verification.md` 管“**测什么产品预期**”，`docs/testing/` 管“**怎么分层测、用什么环境和替身测、当前测了什么及缺口在哪**”。

1. **准入标准（Must Enter）**：
   - `strategy.md`（或 `qualification.md`，按需，Living Spec）：U/Q/I/R 测试分层职责、确定性/注入测试原则、依赖或事实资格核验流程；
   - `environment.md`（Living Spec）：容器/Mock/夹具/证书/外部服务的环境前置与自检命令；
   - `traceability.md`（领域映射 + Living State）：设计要求→测试入口映射表、当前源码与最近发布实测快照（带 commit/环境/配置）、已知覆盖缺口、依赖资格现状；
   - `benchmarks.md`（Living State）：当前性能基线、压测前提、退化红线（如 >5% 退化失败）与优化对比（改动热点路径后必须实测对比）；
   - `test-support/<tool>/`（按需，Living Spec）：自研复杂测试替身/故障注入器的子索引、工具设计、自验证与使用手册（仅编写普通用例时按需读其 `usage-guide.md`）；
   - `reports/`（Append-Only）：里程碑/发版/正式资格审查总结快照（须标 `Commit SHA`、`Date`、`Env`）。
2. **排除红线与典型误判（Must Reject）**：
   - ❌ 在 `traceability.md` 中保留多轮历史批次执行流水或旧版本测试记录（只保留当前源码与最近发布有效快照，历史交 Git）；
   - ❌ 在 `reports/` 中留存失败试错中间态（如 `attempt1/2` 脚本与结果）、原始运行日志或已完成旧实施计划；
   - ❌ 把日常 CI/本地生成的 JUnit XML、覆盖率 HTML、FlameGraph、原始压测 JSON 放进 `docs/testing/`（→ 必须放 `.gitignore + .aiignore` 的 `reports/` 或 `build/reports/`）；
   - ❌ 让 `test-support/<tool>/` 反向定义或覆盖主产品设计语义；
   - ❌ 把“测试文件存在”或“单层 PASS”或“历史快照 PASS”写成当前全量验证通过。
3. **写法与拆分粒度判据**：
   - `traceability.md` 映射表必须按**产品领域/能力**组织，严禁按批次/工单号追加补丁表；
   - 每条实测结果必须标明测试层（U/Q/I/R）、commit 基线、配置矩阵及明确的**未覆盖范围**；
   - `reports/<milestone>/` 若含大型机器 JSON 证据，必须同步加入 `.aiignore`。
4. **生命周期更新动作**：
   - `strategy.md` / `environment.md` / `test-support/`：按主题原地覆写；
   - `traceability.md`（当前实测节）与 `benchmarks.md`：只替换当前值；新增/删除用例时同步更新领域映射表与覆盖缺口；
   - `reports/`：仅在里程碑/发版/正式资格审查完成时追加，日常迭代不写。
5. **联动同步清单（Ripple Checklist）**：
   - 实测发现覆盖缺口收口或新增验证限制 → 同步更新 `docs/state.md` 的“已知产品与验证限制”摘要；
   - 依赖资格测试暴露上游不满足设计前提 → 升级为 Design Blocker（记入 `docs/state.md` + 受影响 `design/` 主题 + `engineering/dependencies/<pkg>.md`）。
6. **膨胀与健康体检信号**：
   - `traceability.md` 超过 **500～600 行** → 先清除旧批次流水；仍超载则保留 `traceability.md` 为总览与当前实测快照，将“要求→用例映射表”按领域拆入 `docs/testing/traceability/<domain>.md`（或由脚本从测试标注/manifest 自动生成）。

---

### 3.5 `docs/state.md`（唯一现行状态快照 — Living State）

1. **准入标准（Must Enter）**：
   - 全仓唯一集中存放**易变当前值**的地方，只包含 4 块内容：
     1. 当前源码身份（版本号、源码 commit 基线、精确关键依赖版本/revision）与最近已发布身份（包名/版本/日期/产物摘要）；
     2. 当前活动任务（指向进行中的 `docs/plans/active/`，无则写“无”）；
     3. 当前未决的 Design Blocker 列表（冲突点、影响范围与所需裁决，无则写“无”）；
     4. 当前已知产品与验证限制摘要（明细链接 `docs/design/` 与 `docs/testing/traceability.md`）。
2. **排除红线与典型误判（Must Reject）**：
   - ❌ **历史流水账**：任何“2026-10-01 完成 B1… 2026-10-08 完成 B2… 2026-11-02 发布 0.14.0…”的历史堆积；
   - ❌ 排错尝试过程、首诊断/重试日志、本机临时构建目录或日志路径；
   - ❌ 重复拷贝大段验证明细表或产品契约正文。
3. **写法与预算判据**：
   - 建议 **≤150 行（硬上限 250 行）**；高密度条目化，一条状态一行或一段简述 + 权威链接。
4. **生命周期更新动作**：
   - **严格“只替换当前值”**：新提交基线覆盖旧基线，新发布覆盖“最近已发布”，已关闭的任务和已裁决的 Blocker 立即移除（或转为限制/已归位后删除）。
5. **联动同步清单（Ripple Checklist）**：
   - 更新发布身份 → 必核对 `docs/testing/traceability.md` 的发布验证身份一致；
   - 移除活动任务 → 必确认对应 `docs/plans/active/` 已沉淀并删除；
   - 关闭 Design Blocker → 必确认裁决结果已落盘至 `docs/design/` 与 `docs/adr/`。
6. **膨胀与健康体检信号**：
   - 超过 150 行即预警、超 250 行由 CI 阻断——首先清理历史流水与越权正文；若超大型多包项目因当前依赖身份表过长触发上限，将逐包身份明细下沉至 `docs/testing/traceability.md` 或构建锁文件真源。

---

<a id="adr-domain"></a>

### 3.6 `docs/adr/`（关键决策依据域 — Append-Only History）

1. **准入标准（Must Enter — 须同时满足以下 3 项条件）**：
   - 涉及范围边界、模块依赖方向、公开契约取舍、并发/生命周期/容错核心语义、关键技术栈或依赖选型，或对既有关键决策的实质修订；
   - **且存在真实讨论过的被否决替代方案**，未来 AI 或新人容易在不知情时重新引入错误方案；
   - 须有可核实来源（维护者确认、已有权威文档或可核实历史证据）。
2. **排除红线与典型误判（Must Reject）**：
   - ❌ 无产品行为变化的依赖小版本同步（如“同步 dep 0.2.3，不改 API”）；
   - ❌ 项目讨论或施工阶段切换（如“正式进入 L1/L2/L3/L4”）；
   - ❌ 纯文档整理、改名、格式调整、日常重构流水；
   - ❌ 未收敛的待决问题（留设计主题或 `plans/active/`，不占 ADR 号）；
   - ❌ 从现有代码结构反向臆测、补造历史动机、否决理由或确认日期；
   - ❌ 在 ADR 中另行建立一套与 `docs/design/` 并列或矛盾的现行规则，或复制完整 API/算法正文。
3. **写法、拆分粒度与防并发编号判据（默认优先：按领域分桶，重大决策独立成页）**：
   - **领域主题分桶（`docs/adr/topics/<domain>.md`，默认优先策略）**：实战项目经深入设计讨论通常累积数十至上百条有效契约取舍，默认直接按设计领域/主题分桶建账（单桶 ~100～300 行），条目采用紧凑结构（Status / Date / Scope / Context & Rationale / Decision / Rejected Alternatives），避免目录碎片化或单文件数千行膨胀；
   - **重大决策独立成页（`docs/adr/ADR-NNN-<slug>.md`）**：仅对全局横切大决策、需要被 Linter/ArchUnit/CI 报错直接回指路径的红线决策，或包含长篇背景、压测对比与正反代码例的关键决策独立成页（仅寥寥数条决策的极简项目也可全用独立成页）；
   - **编号策略（全仓二选一，写明于 `docs/adr/index.md`）**：① **按域前缀自增**（推荐多 Agent 并行，如独立用 `ADR-001`，各分桶用 `ADR-ROUTE-001`/`ADR-SUB-001`，跨分支天然零编号碰撞）；② **全局统一流水号**（存量项目沿用 `D-001`/`D-RCAC-001`，合入前校验唯一性）。
   - 统一由轻量 `docs/adr/index.md` 索引导航。
4. **生命周期更新动作**：
   - **只追加、不重排、不复用编号、不填补历史编号空缺**；
   - **存量旧编号的分流策略（全量无损分桶 vs 索引直达降级法）**：存量 `decisions.md` 迁入 `docs/adr/topics/` 时先量化盘点非决策纯过程流水占比——若纯流水占比高或导致分桶超载，对不符合新准入门槛的旧编号（仅确认既有行为、无被否决方案或无行为变更同步）采用**“索引直达降级法”**，不重排编号也不强建空壳页，仅在 `docs/adr/index.md` 保留一行编号索引直达现行设计契约并注明原记录由 Git 追溯；若绝大部分为实质决策、纯过程流水占比很低且按领域分桶后各桶均 ≤400 行，**优先全量无损分桶**（保留原 H2 标题不变以保锚点，并将已冻结的阶段/Q 项清单收口至 `docs/adr/design-stages.md`），避免为少量条目引入逐条删减裁决风险；
   - **历史讨论流水退场交 Git（引用反查最小吸收法）**：既有 `discussion-log.md` 退场时，先全仓反查指向它的唯一锚点集合，将未被现行主题或对应 ADR 涵盖的关键事实与证据边界最小吸收进 `docs/adr/index.md` 或对应领域桶，纯过程上下文改为 `<sha>:<path>#<anchor>` 行内代码 Git 坐标，随后删档交 Git 追溯、不再常驻维护；
   - 旧决策被推翻时，不删除旧条目，将其状态改为 `Superseded by ADR-XXX`，并在新条目写明修订关系；
   - 严禁以措辞审美统一为由反复重写历史条目。
5. **联动同步清单（Ripple Checklist）**：
   - 新增或修订 ADR → 必同步更新其 `Scope` 指向的现行规范（`docs/design/` 或 `docs/engineering/`）与 `docs/adr/index.md`；**只写 ADR 不更新现行规范不算完成**。
6. **膨胀与健康体检信号**：
   - 单份 `topics/<domain>.md` 超过 **400 行且跨越 ≥2 个独立子域** → 先收紧后续准入，再按更细子域拆桶并更新 `docs/adr/index.md`（不设全局总上限）；
   - `docs/adr/` 顶层存在超过 **400 行** 的巨型单体文件（如历史 `decisions.md`、`discussion-log.md`，不含 `index.md`）→ 触发按正交领域分桶至 `topics/` 并将讨论流水退场交 Git。

---

### 3.7 `docs/plans/`（临时任务计划与接力域 — Ephemeral Plan）

1. **准入标准（Must Enter）**：
   - 跨多文件、跨会话或多 Agent 协作的新功能开发、大重构或专项整改方案，需要提前对齐 Goal/Non-Goals、接口草案、边界清单、验证计划与 `Execution State / Handoff` 断点进度。
   - 简单单文件小改或一行修 Bug **无需**建立 `plans/` 文件。
2. **排除红线与典型误判（Must Reject）**：
   - ❌ 已验收合入的旧计划长期滞留在仓库中；
   - ❌ 任何长期规范（`design/`、`engineering/`、`testing/`、`adr/`）或 `AGENTS.md` 反向链接临时计划（仅 `docs/state.md` 可在任务进行期临时链接 `active/`，收尾必须同步清空）；
   - ❌ 多条并行分支共用同一文件名（必须绑定任务/工单号命名：`active/<TASK-ID>-<slug>.md`）。
3. **写法与粒度判据**：
   - 一任务一文件，聚焦本次变更增量；`Execution State / Handoff` 用 `- [x]` / `- [ ]` 实时记录进度、已跑命令与当前阻塞点。
4. **生命周期更新动作**：
   - 进行期随时更新 Handoff 进度；
   - **合入收尾原子动作**：① 将长期有效设计沉淀进 `docs/design/`；② 重大取舍记入 `docs/adr/`；③ 新增测试入口记入 `docs/testing/traceability.md`；④ **删除该计划文件，交 Git 追溯**（仅审计/合规强要求留痕时移入 `.aiignore` 屏蔽的 `archive/`）。
5. **联动同步清单（Ripple Checklist）**：
   - 启用或关闭任务计划 → 同步更新 `docs/state.md` 的“活动任务”节。
6. **膨胀与健康体检信号**：
   - `docs/plans/active/` 中存在对应 PR 已合入或长期停滞的僵尸计划 → 审查时列为**高置信度清理项**，核实结论已沉淀后直接删除。

---

### 3.8 `docs/user-guide/`（对外用户文档域 — 受众隔离层，按需）

- **唯一职责**：面向外部消费方的安装、快速开始、概念、场景示例与公开 API 参考，内容派生自 `docs/design/api-contract.md` 与真实公开接口。
- **核心红线**：严禁混入内部校验报告（如 `*-validation-report.md`）、生成提示词、未确认设计草案或私有实现细节；内部研发默认不加载。

---

### 3.9 `docs/governance/`（受控锁定治理基线 — Pinned Read-Only Snapshot）

1. **准入标准（Must Enter）**：
   - 本仓时刻遵循、需随项目版本锁定以防止外部飘移的通用治理基线快照：`guide-lines.md`、`domain-judgment-rules.md`，以及按需锁定的通用语言工程规范基线（如 `cpp-guidelines-baseline.md`）和跨项目通用的协作方式基线（如 `collaborative-design-protocol.md`，按它写明的场景阅读）。
2. **排除红线与典型误判（Must Reject）**：
   - ❌ 动作型执行协议、建档/设计讨论的启动提示词（`*.prompt.md`）、存量审查工作流（`doc-audit-and-migration.md`）或运行时多 Agent 团队协作协议（→ 全部留在仓外组织/工具侧）；
   - ❌ 本项目专属的架构设计、工程映射、已知差距、例外或状态记录（→ 归对应业务域）；
   - ❌ 在日常业务开发 PR 中私自局部魔改 `docs/governance/` 正文（导致各仓分叉不可同步）。
3. **写法与元数据判据**：
   - 文件顶部必须附带版本锚点（`baseline_source`、`baseline_version`、`synced_at`），保持与上游源规范主仓对应版本逐字一致；上游源规范主仓每次修改基线正文均须递增版本号，杜绝“同版本号、不同正文”。
4. **生命周期更新动作**：
   - **日常只读**；仅在维护者发起**显式规范升级任务**时整份覆盖替换新版本基线，并更新版本锚点。
5. **联动同步清单（Ripple Checklist）**：
   - 升级 `docs/governance/` 中的任一基线版本 → **必须**联动运行仓外 `doc-audit-and-migration` 协议检查并整理受影响的仓内文档，确保“锁定基线版本”与“仓内文档现状”始终 100% 对齐。
6. **膨胀与健康体检信号**：
   - `docs/governance/` 不参与日常膨胀预警，但须核查：① 全部文件是否具备版本锚点；② 是否混入了提示词或项目专属业务内容；③ 仓内文档是否滞后于当前锁定版本。

---

## 4. 高频研发事件 → 文档联动路由矩阵（Event-to-Doc Matrix）

Agent 在日常执行以下 14 类高频研发与治理事件时，直接按表确定**主写入真源、联动检查项与常见误写禁区**：

| # | 高频研发事件 | 主写入真源（必改） | 联动检查与同步项（按需更新） | 常见误写禁区（严禁） |
| :--- | :--- | :--- | :--- | :--- |
| **E1** | **新项目冷启动 / 明确初期范围** | `docs/design/index.md`（及必要基础主题）+ 根 `AGENTS.md` 文档路由 | 若已有工程/构建确认约定，建 `docs/engineering/`；暂无历史决策不建空 ADR 条目 | 把建档提示词、模板占位或未确认建议写成既定项目约束 |
| **E2** | **设计讨论形成常规已确认结论** | 对应 `docs/design/<topic>.md`（原地写为现行设计） | `docs/design/verification.md`（同步验收场景）；新增主题时更新 `design/index.md` | 仅把结论记在聊天或 ADR 而未同步归属设计主题；无重大取舍硬编 ADR 号 |
| **E3** | **设计/架构形成重大取舍（含被否决方案）** | 对应 `docs/design/<topic>.md`（现行语义）+ `docs/adr/`（背景、决定、被否决方案） | `docs/adr/index.md`；若影响验收场景同步 `design/verification.md`；可机检规则同步规划 Linter 回指 | 在 ADR 中复制完整设计正文；或只写 ADR 不更新现行设计 |
| **E4** | **设计修订推翻早先已确认契约** | 受影响的 `docs/design/<topic>.md`（原地覆写）+ `docs/adr/`（新增修订 ADR 并将旧 ADR 标 `Superseded`） | `design/verification.md`、`testing/traceability.md`；未明细节处标“修订后待重新确认”；对外变化同步 `user-guide/` | 保留过时契约并把新规则当补丁节贴在文末；默默确认尚未讨论的连锁细节 |
| **E5** | **发现代码/依赖与设计实质冲突（Design Blocker）** | `docs/state.md`（登记 Design Blocker）+ 受影响 `docs/design/<topic>.md`（记录预期、实际、证据与影响） | 若源于上游依赖，同步 `docs/engineering/dependencies/<pkg>.md`；挂起受影响范围交维护者裁决 | 默默改设计迁就代码，或默默改代码绕过设计，或在纯整理中夹带语义改动 |
| **E6** | **启动跨多文件新功能或大重构** | `docs/plans/active/<TASK-ID>-<slug>.md` | `docs/state.md`（登记活动任务） | 在未定稿时提前把推测性草案直接写成已确认契约 |
| **E7** | **完成功能/重构并合入主分支（收尾）** | 长期结论沉淀至 `docs/design/`、`docs/engineering/`、`docs/adr/`、`docs/testing/traceability.md`（同步原地清理该阶段已完结的正文分期标注）；**删除** `plans/active/` 对应计划 | `docs/state.md`（更新当前源码基线、清空已完成活动任务）；若对外 API 变动同步 `user-guide/` | 把已完成的 `implementation-plan.md` 长期留在仓库；在设计文档标题或已完结正文中滞留 `Phase 1/2`、“阶段 P1～P6”等过期分期标记 |
| **E8** | **修 Bug 或踩到高隐蔽性深坑** | 首次可直接在代码/单测闭环；同类深坑 ≥2 次或高度隐蔽（如编译器/并发/三方库坑）→ `docs/engineering/pitfalls.md` | 若可自动拦截，直接下沉 Linter/单测/CI 门禁；若暴露设计缺口，走 E2/E5 | 把编译器/测试宏深坑塞进 `docs/design/`；把已被 Linter 拦死的坑继续堆在 `pitfalls.md` |
| **E9** | **升级上游依赖版本** | • **无行为/边界变更**：仅改构建/锁文件真源 + `docs/state.md`（及 `traceability.md` 实测身份）<br>• **有消费边界变更**：原地更新 `docs/engineering/dependencies/<pkg>.md` | 若改变产品支持边界或引入新限制，按 B1 同步 `design/requirements.md` 与 `state.md`；重大升级取舍记 `adr/` | 为无行为变更的小版本同步编 ADR 号；在 `dependencies/` 末尾按版本号不断追加补丁节 |
| **E10** | **新增测试、调整策略或跑完验证** | • 新验收场景：`design/verification.md`<br>• 策略/替身变更：`testing/strategy.md` / `test-support/`<br>• 入口映射与当前实测结果：`testing/traceability.md` | 若收敛或新增覆盖缺口，同步 `docs/state.md` 限制摘要；热点优化更新 `testing/benchmarks.md` | 把单次实测日志写进 `design/verification.md`；在 `traceability.md` 堆叠历史批次流水 |
| **E11** | **正式发版（Release）** | `docs/state.md`（覆盖“最近已发布”当前值）+ `docs/testing/traceability.md`（更新当前发布验证） | 里程碑/发版总结归 `docs/testing/reports/<release>/`（剔除试错中间态，大型 JSON 入 `.aiignore`） | 在 `state.md` 追加多版本发布历史流水；在 `build-and-release.md` 硬编码每次发版哈希 |
| **E12** | **存量老项目初次逆向建档** | `docs/design/`（带日期/commit/覆盖边界的证据基线，显式区分实现观察与差异）+ `docs/engineering/coding-guidelines.md`（标明三类规则适用范围与 Legacy 豁免）+ `AGENTS.md` 文档路由 | 仅将有可核实来源的历史决策记入 `docs/adr/`（缺来源则留空说明，不补造） | 把观察到的偶然代码行为自动升格为永久契约；逆向推断编造历史决策理由；顺手重构老代码 |
| **E13** | **纯文档审查整理 / 动态膨胀体检** | 仅改受影响文档的组织、消融、分片、去重、过期表述与断链（健康时报告“无需整理”） | 全仓同步更新受影响的 `index.md`、`AGENTS.md` 路由与交叉锚点；执行全仓链接/残留/格式机械门禁 | 夹带源码/测试/构建/版本号修改；静默删减有效不变量或覆盖缺口；低收益重洗历史 ADR |
| **E14** | **同步升级仓内治理基线版本** | `docs/governance/`（整份替换为新版基线并更新 `baseline_version`/`synced_at`） | 同步运行仓外 `doc-audit-and-migration` 对全仓文档做增量对齐整理，并跑完 5 项机械验收门禁 | 只替换 `docs/governance/` 不核对仓内文档兼容性；在日常业务 PR 中私自局部魔改锁定基线；把审查工作流/提示词拷进 `docs/governance/` |

---

## 5. 交叉引用与防双份维护细则

1. **三档引用原则（消除“到处复制”与“到处只甩链接看不懂”两个极端）**：
   - **唯一真源处**：写清完整规则、前置条件、边界表与验收预期；
   - **强关联入口处**（如 `AGENTS.md` 路由表、`state.md` 限制摘要、`design/index.md`）：只写 **1 句结论摘要 + 指向真源的同仓相对路径链接（带标题锚点）**；
   - **普通提及处**：仅写内联相对链接，不重复展开细则。
2. **双份维护违规判据（审查时直接判 FAIL）**：
   - 同一套公开类型/选项定义、构建开关清单、依赖矩阵、错误映射表、支持矩阵或限制细则，在仓库内两处及以上同时维护完整正文 → 必须保留唯一真源，其余位置压实为 1 句摘要 + 链接。
3. **链接合法性红线**：
   - 同仓一律用相对路径链接，且单独检出本仓时文件与标题锚点均可解析；
   - 跨仓一律用**包名/仓库名 + 契约主题/接口名**纯文字引用，严禁出现**解析后越出当前仓库根目录的跨仓相对路径**（深层目录合法回指同仓文件的 `../` 不按字面层级数机械判错）。

---

<a id="legacy-doc-split"></a>

## 6. 混杂旧文档的逐段拆解与归位判定法（审时 / 迁移专用）

审查存量项目时，经常遇到“**一份旧文档同时混杂了 2～3 类生命周期或文档域**”（例如一份旧 `implementation-plan.md` 同时装了阶段进度、日常测试命令与发布资格检查项，或一份 `internal-structure.md` 同时装了并发架构与编译器深坑）。此时**禁止以“整个文件”为单位硬塞进某一个域**，必须执行逐段拆解归位：

1. **逐节定性（Section-Level Triage）**：按二级/三级标题将旧文件切成独立语义段落，对每一段单独跑一遍第 1 章《写前四问》和第 2 章《灰色边界裁决表》，标出 5 种去向之一：
   - **保留原处**：确实属于本文件所在域与生命周期；
   - **迁入目标真源**：属于另一域的长期规则或现行状态（原地并入目标文件对应主题节，不追加补丁节）；
   - **压实为摘要 + 链接**：本文件仅需提及、完整真源已在别处；
   - **剥离外置 / 归入 `governance/`**：动作型提示词、审查工作流与多 Agent 团队协作协议剥离外置；跨项目通用文档/语言工程规范基线或协作方式基线（如协同设计协议）如需随仓锁定，整份归入 `docs/governance/`（标明版本锚点），本仓专属绑定留在 `docs/engineering/coding-guidelines.md`；
   - **淘汰交 Git**：已完成的一次性施工进度、旧批次执行流水、失败试错日志、已被工具链拦截的旧坑。
2. **语义零丢失逐条核对**：拆解完成后，对照原文件逐条核对所有**产品不变量、错误映射、资源释放契约、兼容性边界、安全前提、已批准例外与已知覆盖缺口**，确保 100% 在对应真源中可追踪，零静默丢失。
3. **清理空壳与旧引用**：若旧文件全部有效内容已迁出（或仅剩历史流水），删除该旧文件，并全仓检索其旧文件名与锚点，确保除历史 `docs/adr/` 追溯外正文零残留。
