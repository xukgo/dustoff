# Dustoff 协作入口

Dustoff 是 Rust 编写的 Linux / Windows 构建产物定时清理工具，按平台交付单一可执行文件，涉及不可撤销的永久删除。
**当前授权范围（2026-12-17）**：维护者已授权实施 **P0～P4**（产品源码、Rust 工程与构建配置、测试、必要工程配置与实施进度文档），目标为 `run --dry-run` 完整流程及 P4 初始化、历史与审计。历史写入端只用沙箱已知结果验证。以下仍需另行授权：P5～P6（真实删除、调度与发布）、真实永久删除能力、产物只读属性修改能力、`git commit` / `git push`、组织级工程规范仓库修改、真实用户目录操作。新增或替换重要 Rust 库仍须先征得授权。 第一轮专项修复补充：维护者已批准 Windows 只读观察所需的 `windows-sys`（仅身份、链接数与重解析点只读查询，见 [Windows 只读观察依赖与交叉检查](docs/engineering/build-and-release.md#windows-只读观察依赖与交叉检查)）；未授权真实删除、属性修改或 P5 及以上能力。 R01 设计修订（2026-12-16，维护者选择方案 B）：授权实现 Dustoff 自有运行日志的归属清单与轮转清退，仅限清单可证明归属的日志文件（见 [运行日志归属与轮转](docs/design/observability.md#运行日志归属与轮转)）；仍不授权删除构建产物、修改属性或 P5 及以上能力。 第三轮专项修复补充（2026-12-16）：维护者确认归属清单 v2 与 128 bit 归属令牌，并确认复用既有直接依赖的特性提供随机源——`rustix` 的 `rand`（Linux `getrandom`）与 `windows-sys` 的 `Win32_Security_Cryptography`（仅 `BCryptGenRandom`），不新增 crate，不扩大 Windows API 的其他使用范围（见 [依赖与特性](docs/engineering/build-and-release.md#依赖与特性)）；不实现版本 1 清单自动迁移。

2026-12-17 维护者批准 Windows 清单首次发布方案 A。允许既有 `windows-sys` 的 `MoveFileExW`（标志为 0）仅用于同目录运行日志归属清单首次发布，不覆盖、不重试。见 [ADR-SAFE-051](docs/adr/topics/safety.md#adr-safe-051)。

2026-12-17 维护者追加授权 **P5**（受限永久删除与真实单轮 `dustoff run`，含限定在沙箱测试内的 Windows 单链接 `FILE_ATTRIBUTE_READONLY` 清除、单次重试与安全恢复），全部测试仍严禁操作真实用户目录，且未新增或替换 crate、未新增特性；P5 改动已提交至 `60df876`。

2026-12-17 维护者追加授权 **P6**（`daemon` 后台调度、信号重载与发布交付），并确认按 [ADR-ENG-010](docs/adr/topics/engineering.md#adr-eng-010) 在 Linux 引入 `signal-hook 0.3.18`（`default-features = false`，仅 `SIGINT`/`SIGTERM` 标志注册）、在既有 Windows `windows-sys 0.101.0` 启用 `Win32_System_Console`（仅 `SetConsoleCtrlHandler`）。**`git commit` / `git push` 与真实用户目录操作仍需另行授权**。

## 按任务阅读

先明确需要核对的规则，只读与任务相关的内容。

| 任务 | 阅读路径与处理边界 |
| --- | --- |
| 接续实施任务 | 从[活动任务](docs/state.md#活动任务)确认授权、当前阶段及验证缺口，再按任务核对[工程基线适用范围](docs/engineering/coding-constraints.md#工程基线适用范围)与对应设计 |
| 删除结果未知 | [状态与计数](docs/design/observability.md#清理结果与成功次数)、[退出码](docs/design/api-contract.md#历史查询结果)和[验收](docs/design/verification.md#删除结果未知) |
| 编码边界与验证分层 | [项目约束](docs/engineering/coding-constraints.md)、[需求映射](docs/design/verification.md#需求与验证层次)和[资格验证](docs/engineering/build-and-release.md#验证与资格) |
| daemon 启动与等待 | [调度契约](docs/design/api-contract.md#daemon-首轮与轮间等待)和[验收](docs/design/verification.md#daemon-首轮与轮间等待) |
| 单次运行退出码 | [故障分级](docs/design/api-contract.md#单次运行退出码)和[验收](docs/design/verification.md#单次运行退出码) |
| 硬链接与释放量 | [最后链接计量](docs/design/cleanup-safety.md#硬链接与释放量)、[计量下界](docs/design/observability.md#审计失败与统计完整性)和[验收](docs/design/verification.md#硬链接与释放量) |
| Windows 只读重试与硬链接 | [保留及重试](docs/design/cleanup-safety.md#windows-只读重试与硬链接)和[验收](docs/design/verification.md#windows-只读重试与硬链接) |
| 跨轮换盘与路径复用 | [路径授权](docs/design/discovery.md#跨轮扫描根授权)、[风险提示](docs/design/requirements.md#本地文件系统信任边界)和[验收](docs/design/verification.md#跨轮扫描根授权) |
| 跨挂载发现与独立扫描根 | [入口授权](docs/design/discovery.md#发现阶段的挂载边界)和[验收](docs/design/verification.md#发现阶段的挂载边界) |
| 绑定挂载别名与保护范围传递 | [别名保护](docs/design/discovery.md#绑定挂载别名保护)、[保护范围的传递](docs/design/discovery.md#保护范围的传递)、[保护证据的合并](docs/design/discovery.md#保护证据的合并与归属)和[验收](docs/design/verification.md#第五轮修复验收表) |
| Windows 内部 Junction | [入口保留与复核](docs/design/cleanup-safety.md#windows-内部-junction)和[验收](docs/design/verification.md#windows-内部-junction) |
| 产物内部挂载点 | [保留与复核](docs/design/cleanup-safety.md#候选内的挂载边界)、[平台验证](docs/design/architecture.md#平台安全与依赖选型)和[验收](docs/design/verification.md#挂载边界与选择性清理) |
| 配置路径与多扫描根 | [解析规则](docs/design/api-contract.md#路径解析与配置快照)、[扫描根准入](docs/design/api-contract.md#扫描根准入)、[全局排除](docs/design/discovery.md#扫描根与全局排除)和[验收](docs/design/verification.md#路径解析与全局排除) |
| 历史记录字段与策略来源 | [字段定义](docs/design/observability.md#历史记录字段)和[验收](docs/design/verification.md#历史记录字段) |
| 清理尝试与锁拦截统计 | [状态计数](docs/design/observability.md#历史汇总口径)、[查询输出](docs/design/api-contract.md#历史查询结果)和[验收](docs/design/verification.md#历史汇总口径) |
| 历史查询并发与繁忙 | [共享锁](docs/design/architecture.md#历史查询共享锁)、[查询结果](docs/design/api-contract.md#历史查询结果)和[验收](docs/design/verification.md#历史查询共享锁) |
| 审计路径可表示性 | [候选资格](docs/design/cleanup-safety.md#审计路径可表示性)和[验收](docs/design/verification.md#审计路径可表示性) |
| 日志与历史写入安全 | [单链接要求](docs/design/observability.md#运行文件写入与硬链接)和[验收](docs/design/verification.md#运行文件写入与硬链接) |
| 历史文件互斥 | [三把锁与预演例外](docs/design/architecture.md#历史文件互斥)和[验收](docs/design/verification.md#历史文件互斥) |
| 同日志目录互斥 | [竞争告警](docs/design/observability.md#轮次锁竞争告警)、[锁顺序与持有范围](docs/design/architecture.md#日志目录互斥)和[验收](docs/design/verification.md#日志目录互斥) |
| 运行日志失效与恢复 | [停止条件](docs/design/observability.md#运行日志失效与恢复)和[验收](docs/design/verification.md#运行日志失效与恢复) |
| 历史追加与断电风险 | [写入确认](docs/design/observability.md#历史追加成功判据)和[验收](docs/design/verification.md#历史追加成功判据) |
| 历史路径切换 | [保护期限与查询范围](docs/design/observability.md#历史路径切换)和[切换验收](docs/design/verification.md#历史路径切换) |
| 运行文件与产物重叠 | [自动保护](docs/design/cleanup-safety.md#运行文件与清理范围重叠)、[记录职责](docs/design/observability.md#记录输入与输出)和[验收](docs/design/verification.md#运行文件保护) |
| daemon 轮次内配置变化 | [授权失效](docs/design/api-contract.md#轮次内配置变化)、[记录边界](docs/design/observability.md#记录输入与输出)和[验收](docs/design/verification.md#轮次内配置变化) |
| 模块协作与失败传播 | [交接总表](docs/design/architecture.md#模块交接与失败传播)、[命令分流](docs/design/api-contract.md#命令分流与生命周期)、[配置校验](docs/design/api-contract.md#配置校验)、[发现证据](docs/design/discovery.md#发现结果交接)、[执行边界](docs/design/cleanup-safety.md#评估与执行交接)、[记录职责](docs/design/observability.md#记录输入与输出)、[历史查询](docs/design/observability.md#历史查询与尾行恢复)与[协作验收](docs/design/verification.md#模块交接) |
| 需求溯源 | 先读[需求继承与阅读路径](docs/design/index.md#需求继承与阅读路径)，再按需核对[原始 FRD](docs/frd.md)，保留原文 |
| 信号、日志轮转、时间戳、错误与测试 | 查[工程边界](docs/engineering/build-and-release.md#信号运行日志与错误处理)和[验收](docs/design/verification.md#退出信号与运行日志) |
| CLI、配置路径、时长与历史编解码 | 查[工程选型](docs/engineering/build-and-release.md#cli-与数据编解码)、[路径与初始化](docs/design/api-contract.md#配置路径与初始化)和[验收](docs/design/verification.md#配置入口与编解码) |
| Rust 工具链、平台依赖与文件锁 | 查[工程基线](docs/engineering/build-and-release.md)、[平台与锁验收](docs/design/verification.md#平台与锁互操作)及[工程决策](docs/adr/topics/engineering.md) |
| kondo-lib 升级、遍历与名称匹配 | 查[发现依赖](docs/engineering/build-and-release.md#项目发现依赖)、[发现验收](docs/design/verification.md#项目发现与剪枝)及[规则验收](docs/design/verification.md#自定义规则校验与顺序) |
| 协同设计 | 必读[协同设计协议](docs/governance/collaborative-design-protocol.md)和[设计入口](docs/design/index.md)，从[活动任务](docs/state.md#活动任务)与[阻塞项](docs/state.md#design-blocker)接续，正式切换层级须维护者确认 |
| 总体架构、平台安全与重要选库 | 查[职责](docs/design/architecture.md#运行模型)、[矩阵](docs/design/architecture.md#依赖方向)、[流程](docs/design/architecture.md#单轮数据流)、[生命周期](docs/design/architecture.md#资源生命周期与恢复)、[安全与选型](docs/design/architecture.md#平台安全与依赖选型)及[验收](docs/design/verification.md#架构与生命周期) |
| 产品范围、删除资格与配置重载 | 查[配置恢复](docs/design/api-contract.md#daemon-配置失效与恢复)、[产品范围](docs/design/requirements.md#产品范围与非目标)、[故障范围](docs/design/requirements.md#删除资格与故障范围)、[授权验收](docs/design/verification.md#删除授权)与[重载验收](docs/design/verification.md#配置重载)，涉及取舍时查[决策索引](docs/adr/index.md) |
| 选择性清理、标记豁免、目标匹配深度 | 查[保护范围](docs/design/cleanup-safety.md#选择性清理与豁免标记)、[自定义规则](docs/design/discovery.md#自定义规则授权)和[对应验收](docs/design/verification.md#保护范围与目标匹配) |
| 锚点、多类型项目与内嵌仓库 | 查[依赖核查](docs/state.md#待验证依赖假设)与[身份及保护验收](docs/design/verification.md#项目身份与内嵌仓库) |
| 本地信任、重叠候选、并发变化与审计异常 | 查[信任边界](docs/design/requirements.md#本地文件系统信任边界)、[删除前复核](docs/design/cleanup-safety.md#重叠候选与删除前复核)、[审计失败与统计](docs/design/observability.md#审计失败与统计完整性)和[验收](docs/design/verification.md#并发变化与审计异常) |
| 精确授权与活跃构建锁 | 查[授权边界](docs/design/discovery.md#内置产物许可与多级路径)、[构建锁](docs/design/cleanup-safety.md#活跃构建锁)和[对应验收](docs/design/verification.md#精确授权与构建锁) |
| 内置产物分级与证据 | 查[许可矩阵](docs/design/discovery.md#内置产物许可矩阵)、[证据判据](docs/design/discovery.md#产物身份证据)和[分级验收](docs/design/verification.md#内置产物分级) |
| 上游复用、内置许可、多级路径与嵌套发现 | 查[复用边界](docs/design/discovery.md#项目发现与上游复用)、[内置许可](docs/design/discovery.md#内置产物许可与多级路径)、[发现剪枝](docs/design/discovery.md#嵌套项目与发现剪枝)和[发现验收](docs/design/verification.md#项目发现与剪枝) |
| 通配语法、版本控制目录、非法规则、声明顺序与阈值继承 | 查[目标语法](docs/design/discovery.md#自定义规则授权)、[目录保护](docs/design/discovery.md#版本控制目录保护)、[配置校验与优先级](docs/design/discovery.md#候选合并与阈值继承)和[对应验收](docs/design/verification.md#自定义规则校验与顺序) |
| 活跃度、预演估算、历史状态与统计 | 查[时间和空间口径](docs/design/cleanup-safety.md#活跃度与预演估算)、[成功判定](docs/design/observability.md#清理结果与成功次数)和[统计验收](docs/design/verification.md#选择性清理与统计) |
| 设计变更 | 改变可观察行为、接口、错误与重试、状态、并发、生命周期、兼容或信任边界时，查相关设计与已有决策依据，先确认再变更 |
| 普通实现（获授权后） | 按[设计入口](docs/design/index.md)定位最少相关主题。按规格实现、修复偏差、补测试或等价重构默认不读治理与决策历史，不改契约 |
| 新增、归位、核查文档职责或升级基线 | 按需读[文档总纲](docs/governance/guide-lines.md)与[分域手册](docs/governance/domain-judgment-rules.md)。锁定基线只读，仅显式升级时整份同步 |

## 同步与红线

- 重要 Rust 库的选型不适用高置信度直接裁定。涉及文件系统与删除、锁、信号与运行时、项目识别、配置解析或审计持久化等关键能力时，先向维护者说明候选、版本依据、取舍与建议，获得明确确认后才能定案、引入或推进依赖该选择的代码。调研、FRD 推荐和版本核查均不代表批准。选库确认不替代编码授权。
- 协同设计中，维护者授权直接裁定有充分依据、符合已确认约束的高置信度事项，同轮落盘并注明授权裁定。仅将实质不确定的取舍交维护者讨论，每次一个问题，以具体场景说明影响、可选行为和推荐理由。未经核实的依赖行为仍须标明，阶段切换和实施授权不变。
- 守住[已知约束](docs/design/index.md#已知约束)、MUST NOT、非目标和排除职责。禁止顺手扩大删除范围、放宽保护或绕过检查、篡改或跳过测试。
- 每轮将明确确认的结论原地写入唯一归属主题，同步受影响主题与验收规格（条件、动作、预期结果），移除已解决问题。主题变化更新索引和路由。接口、依赖或构建变化同步归属文档。
- 有证据且存在真实取舍与被否决方案的重大决定同步记录 ADR。候选、待验证假设、实现观察与已确认契约分开标注，沉默不视为确认，历史结果不能证明当前通过。
- 设计、工程约定和实际行为冲突时，列出预期、实际、证据与影响，登记 Design Blocker，暂停受影响部分交维护者裁决。禁止暗改规格迁就实现。
- 当前明确任务授权优先，其次为局部加严规则，再次为根规则。子目录不得覆盖根安全与防造假红线。工具适配层仅引用本入口并补充工具专属项。
- 每轮文档改动后运行严格文档检查和 `git diff --check`，另查新增未跟踪文件的空白与文件结尾。
