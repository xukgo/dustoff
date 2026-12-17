# Dustoff 设计入口

> **Scope** 项目目标、需求边界、安全约束与待决问题。
> **Not Covered** 依赖适配细节与实施计划。
> **Source of Truth** 本页维护需求继承与设计归属。原始输入见 [FRD](../frd.md)。

## 目标与设计范围

Dustoff 面向开发者，手动或定期扫描指定开发目录，按每个构建产物目录自身的闲置时间独立判断是否永久删除，保留可审计的清理历史与空间统计。数据安全优先，架构保持精简。

## 需求继承与阅读路径

[原始 FRD](../frd.md) 保留原文，不修改、不删除。除维护者明确修订外，完整继承其产品要求、硬约束、非目标和验收要求，包括下表未展开的细节。推荐架构、模块、附加 Crate 和未经核实的技术推断仅作候选。

已确认的设计主题是对应范围的唯一实施依据。未归位的需求仍须逐项核对原文，遗漏不构成取消。冲突交维护者裁决，修订只更新正式设计，不回写 FRD。

| 任务 | 当前归属与查阅顺序 |
| --- | --- |
| 删除结果未知 | [状态与计数](observability.md#清理结果与成功次数)、[退出码](api-contract.md#历史查询结果)和[验收](verification.md#删除结果未知) |
| 编码边界与验证分层 | [项目约束](../engineering/coding-constraints.md)、[需求映射](verification.md#需求与验证层次)和[资格验证](../engineering/build-and-release.md#验证与资格) |
| daemon 启动与等待 | [调度契约](api-contract.md#daemon-首轮与轮间等待)和[验收](verification.md#daemon-首轮与轮间等待) |
| 单次运行退出码 | [故障分级](api-contract.md#单次运行退出码)和[验收](verification.md#单次运行退出码) |
| 硬链接与释放量 | [最后链接计量](cleanup-safety.md#硬链接与释放量)、[计量下界](observability.md#审计失败与统计完整性)和[验收](verification.md#硬链接与释放量) |
| Windows 只读重试与硬链接 | [保留及重试](cleanup-safety.md#windows-只读重试与硬链接)和[验收](verification.md#windows-只读重试与硬链接) |
| 跨轮换盘与路径复用 | [路径授权](discovery.md#跨轮扫描根授权)、[风险提示](requirements.md#本地文件系统信任边界)和[验收](verification.md#跨轮扫描根授权) |
| 跨挂载发现与独立扫描根 | [入口授权](discovery.md#发现阶段的挂载边界)和[验收](verification.md#发现阶段的挂载边界) |
| Windows 内部 Junction | [入口保留与复核](cleanup-safety.md#windows-内部-junction)和[验收](verification.md#windows-内部-junction) |
| 产物内部挂载点 | [保留与复核](cleanup-safety.md#候选内的挂载边界)、[平台验证](architecture.md#平台安全与依赖选型)和[验收](verification.md#挂载边界与选择性清理) |
| 配置路径与多扫描根 | [解析规则](api-contract.md#路径解析与配置快照)、[扫描根准入](api-contract.md#扫描根准入)、[全局排除](discovery.md#扫描根与全局排除)和[验收](verification.md#路径解析与全局排除) |
| 历史记录字段与策略来源 | [字段定义](observability.md#历史记录字段)和[验收](verification.md#历史记录字段) |
| 清理尝试与锁拦截统计 | [状态计数](observability.md#历史汇总口径)、[查询输出](api-contract.md#历史查询结果)和[验收](verification.md#历史汇总口径) |
| 历史查询并发与繁忙 | [共享锁](architecture.md#历史查询共享锁)、[查询结果](api-contract.md#历史查询结果)和[验收](verification.md#历史查询共享锁) |
| 审计路径可表示性 | [候选资格](cleanup-safety.md#审计路径可表示性)和[验收](verification.md#审计路径可表示性) |
| 日志与历史写入安全 | [单链接要求](observability.md#运行文件写入与硬链接)和[验收](verification.md#运行文件写入与硬链接) |
| 历史文件互斥 | [三把锁与预演例外](architecture.md#历史文件互斥)和[验收](verification.md#历史文件互斥) |
| 同日志目录互斥 | [竞争告警](observability.md#轮次锁竞争告警)、[锁顺序与持有范围](architecture.md#日志目录互斥)和[验收](verification.md#日志目录互斥) |
| 运行日志失效与恢复 | [停止条件](observability.md#运行日志失效与恢复)和[验收](verification.md#运行日志失效与恢复) |
| 历史追加与断电风险 | [写入确认](observability.md#历史追加成功判据)和[验收](verification.md#历史追加成功判据) |
| 历史路径切换 | [保护期限与查询范围](observability.md#历史路径切换)和[切换验收](verification.md#历史路径切换) |
| 运行文件与产物重叠 | [自动保护](cleanup-safety.md#运行文件与清理范围重叠)、[记录职责](observability.md#记录输入与输出)和[验收](verification.md#运行文件保护) |
| daemon 轮次内配置变化 | [授权失效](api-contract.md#轮次内配置变化)、[记录边界](observability.md#记录输入与输出)和[验收](verification.md#轮次内配置变化) |
| 模块协作与失败传播 | [交接总表](architecture.md#模块交接与失败传播)、[命令分流](api-contract.md#命令分流与生命周期)、[配置校验](api-contract.md#配置校验)、[发现证据](discovery.md#发现结果交接)、[执行边界](cleanup-safety.md#评估与执行交接)、[记录职责](observability.md#记录输入与输出)、[历史查询](observability.md#历史查询与尾行恢复)与[协作验收](verification.md#模块交接) |
| 总体架构与故障恢复 | [职责](architecture.md#运行模型)、[依赖矩阵](architecture.md#依赖方向)、[流程](architecture.md#单轮数据流)、[资源与恢复](architecture.md#资源生命周期与恢复)、[平台与选库](architecture.md#平台安全与依赖选型)、[验收](verification.md#架构与生命周期) |
| 内置许可审核 | [许可矩阵](discovery.md#内置产物许可矩阵)、[证据判据](discovery.md#产物身份证据)和[分级验收](verification.md#内置产物分级) |
| 核对范围与禁止事项 | 先读[已知约束](#已知约束)，再核对 FRD 第 1 节 |
| 信号、日志轮转、时间戳、错误与测试 | [工程边界](../engineering/build-and-release.md#信号运行日志与错误处理)与[验收](verification.md#退出信号与运行日志) |
| CLI、配置路径、时长与历史编解码 | [工程选型](../engineering/build-and-release.md#cli-与数据编解码)、[默认路径](api-contract.md#配置路径与初始化)和[验收](verification.md#配置入口与编解码) |
| Rust 工具链、平台依赖与锁 | [工程基线](../engineering/build-and-release.md)、[平台与锁验收](verification.md#平台与锁互操作)及[选型依据](../adr/index.md) |
| 本地信任、重叠候选、并发变化、审计异常 | [信任边界](requirements.md#本地文件系统信任边界)、 [删除前复核](cleanup-safety.md#重叠候选与删除前复核)、[审计失败与统计](observability.md#审计失败与统计完整性)及[验收](verification.md#并发变化与审计异常) |
| 精确授权与活跃构建锁 | [授权边界](discovery.md#内置产物许可与多级路径)、[构建锁](cleanup-safety.md#活跃构建锁)及[对应验收](verification.md#精确授权与构建锁) |
| 上游复用、内置许可与嵌套项目 | [内置许可与多级路径](discovery.md#内置产物许可与多级路径)、[复用边界](discovery.md#项目发现与上游复用)、[发现剪枝](discovery.md#嵌套项目与发现剪枝)及[验收](verification.md#项目发现与剪枝) |
| 讨论 CLI、配置、调度、发现、删除与记录 | 先读[当前设计状态](#当前设计状态)，按需回查 FRD 第 2～4 节，选型建议见第 5 节 |
| 判断删除资格与安全边界 | [安全原则](requirements.md)、[授权验收](verification.md#删除授权)及[决策依据](../adr/index.md) |
| 判断父候选能删哪些内容、规则能匹配多深 | [选择性清理与豁免标记](cleanup-safety.md#选择性清理与豁免标记)、[自定义目标范围](discovery.md#自定义规则授权)及[验收场景](verification.md#保护范围与目标匹配) |
| 锚点、多类型项目与内嵌仓库 | [自定义锚点](discovery.md#自定义规则授权)、[多类型阈值](discovery.md#候选合并与阈值继承)、[内嵌仓库保护范围](discovery.md#版本控制目录保护)及[验收](verification.md#项目身份与内嵌仓库) |
| 核对目标限制、非法配置、规则顺序与阈值继承 | [目标语法](discovery.md#自定义规则授权)、[版本控制目录保护](discovery.md#版本控制目录保护)、[规则优先级与阈值](discovery.md#候选合并与阈值继承)及[对应验收](verification.md#自定义规则校验与顺序) |
| 核对选择性清理的时间、空间与历史 | [活跃度与预演估算](cleanup-safety.md#活跃度与预演估算)、[清理结果与成功次数](observability.md#清理结果与成功次数)及[统计验收](verification.md#选择性清理与统计) |
| 核对验收范围 | 先读[验收规格入口](verification/index.md)，再按能力域查验收场景；旧主题锚点由[兼容入口](verification.md)保留。FRD 第 6 节第 8 项按[重载规则](api-contract.md#daemon-配置失效与恢复)及[验收](verification.md#配置重载)修订，其余 10 项继续继承 |

## 已知约束

见[产品范围与非目标](requirements.md#产品范围与非目标)、[删除资格](requirements.md#删除资格与故障范围)及[本地信任边界](requirements.md#本地文件系统信任边界)。

## 当前设计状态

当前设计层、关键决策、阻塞项及待验证依赖假设统一见[当前状态](../state.md)，未经核验的依赖行为不得作为删除依据。
