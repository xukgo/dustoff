# 当前设计与验证状态

## 当前身份与基线

L3 行为与内部设计，尚未进入实施。无产品源码、构建或发布基线。

## 活动任务

L3 独立设计文档复审首轮五项已在模式 A 复核中关闭，文档语义通过。编码前设计审查 D01 至 D06 已核销，工作区修订未发布，尚未授权实施。严格检查仍有原始 FRD 格式告警。

- 已按 Q65 A 补齐[运行文件单链接写入限制](design/observability.md#运行文件写入与硬链接)，见 [ADR-SAFE-044](adr/topics/safety.md#adr-safe-044)。两平台[写入与竞争场景](design/verification.md#运行文件写入与硬链接)尚未实测。
- 按维护者授权修正[记录模块的平台权限](design/architecture.md#依赖方向)、[旧锁数量说明](adr/topics/safety.md#adr-safe-036)及[路径显示碰撞前提](design/verification.md#审计路径可表示性)，补齐[计量缺口标记](design/observability.md#审计失败与统计完整性)。
- Q66 A 已明确[仅有计量缺口时的查询退出码](design/api-contract.md#历史查询结果)，补齐[混合故障验收](design/verification.md#历史汇总口径)。

按维护者授权确认 D01 [职责与依赖方向](design/architecture.md#依赖方向)、D02 [验证分层](design/verification.md#需求与验证层次)、D03 [抽象与故障注入](engineering/coding-constraints.md)、D04 [平台资格](engineering/build-and-release.md#验证与资格)。依赖图、工具链和双平台行为尚未实测。

已锁定[工程基线](engineering/coding-constraints.md#工程基线适用范围)，当前接续入口为 [V1 分阶段实施计划](plans/active/V1-implementation.md)。尚未启动 P0，等待维护者明确编码授权。首个业务里程碑是完整预演，真实删除另设资格检查。

- D05 / Q67 A 已确认[配置覆盖限制](design/api-contract.md#配置路径与初始化)，见 [ADR-SAFE-046](adr/topics/safety.md#adr-safe-046)。双平台[初始化写入与竞争验收](design/verification.md#配置入口与编解码)待实测。
- D06 / Q68 A 已确认[删除结果未知](design/observability.md#清理结果与成功次数)，见 [ADR-SAFE-047](adr/topics/safety.md#adr-safe-047)。[停止与记账场景](design/verification.md#删除结果未知)待验证。

## 关键决策清单

已细化[路径解析](design/api-contract.md#路径解析与配置快照)、[多根保护](design/discovery.md#扫描根与全局排除)和[目录豁免](design/discovery.md#嵌套项目与发现剪枝)，已明确[跨轮路径授权](design/discovery.md#跨轮扫描根授权)，已确定[单次运行退出码](design/api-contract.md#单次运行退出码)，已确认[daemon 调度](design/api-contract.md#daemon-首轮与轮间等待)。已确认[逐条追加历史](design/observability.md#历史追加成功判据)与[日志故障停止清理](design/observability.md#运行日志失效与恢复)。运行日志采用[标准库写入与轮转](adr/topics/engineering.md#adr-eng-013)。同一实际日志目录的任务遵守[整轮互斥](design/architecture.md#日志目录互斥)。竞争时[仅向标准错误输出告警](design/observability.md#轮次锁竞争告警)。真实轮次按[历史文件互斥](design/architecture.md#历史文件互斥)取得第三把锁。查询采用[非阻塞共享锁](design/architecture.md#历史查询共享锁)。[审计路径无法无损表示](design/cleanup-safety.md#审计路径可表示性)时跳过受影响候选。[历史文件缺失](design/api-contract.md#历史查询结果)返回带缺失标志的空结果。[历史汇总](design/observability.md#历史汇总口径)单列锁拦截，排除在清理尝试之外。[历史记录](design/observability.md#历史记录字段)保留 FRD 九字段。[内部 Junction](design/cleanup-safety.md#windows-内部-junction) 保留入口并选择性清理。其他决策见[决策索引](adr/index.md)。

## 可实施规格准出检查

L3 已按 V1 范围复核八项门禁，原始 FRD 格式告警仍保留，尚未授权实施。以下是设计检查，不代表产品实测或编码授权。

| 项目 | 当前结论 |
| --- | --- |
| 1 目标与约束 | [范围与非目标](design/requirements.md#产品范围与非目标)已明确 |
| 2 主题归属与路由 | 已补齐根入口和设计索引的直达链接，核对各主题 Scope 与二级标题 |
| 3 契约与错误恢复 | 已明确[内部 Junction](design/cleanup-safety.md#windows-内部-junction) 的保护和停止条件，配置错误不发布部分策略 |
| 4 生命周期与并发 | [轮次资源](design/architecture.md#资源生命周期与恢复)、退出与恢复已有设计，平台保证待验证 |
| 5 验收场景 | 已补齐多产物独立判定、深层时间与符号链接场景，已覆盖[Junction 保留与并发变化](design/verification.md#windows-内部-junction) |
| 6 依赖前提 | 发现适配需逐类核查，真实删除另有平台和审计验证要求，见下表 |
| 7 决策追溯 | [决策索引](adr/index.md)保留被取代的轮转选型及替代依据，内部 Junction 取舍见 ADR-SAFE-043 |
| 8 机械检查 | 路由及治理版本锚点已核对。原始 FRD 末尾空行仍使全仓严格检查失败，保留原文 |

## Design Blocker

无未决选型冲突。真实清理仍须通过下列验证。

## 已知产品与验证限制

| 决策时机 | 问题与影响 |
| --- | --- |
| 真实清理启用前 | 两平台须实测[历史文件互斥](design/verification.md#历史文件互斥)、[多读者与读写竞争](design/verification.md#历史查询共享锁)、同一持锁句柄读写、别名及路径替换边界。 |
| 发现适配验收前 | 按[许可矩阵](design/discovery.md#内置产物许可矩阵)逐类验证映射、证据失效和跨项目冲突。默认许可已分级，尚未实测。 |
| 真实删除启用前 | 已确认[可信本地目录前提](design/requirements.md#本地文件系统信任边界)。按[平台安全要求](design/architecture.md#平台安全与依赖选型)验证可检测替换、越界、链接与重试保护，尤其是 Windows 不穿越目标识别 Junction 及其映射变化的能力。 |
| 真实清理启用前 | [标准库日志适配](engineering/build-and-release.md#信号运行日志与错误处理)尚未实测。须验证两平台[写入失败阻断](design/verification.md#运行日志失效与恢复)、[轮转与恢复](design/verification.md#退出信号与运行日志)及多进程竞争。 |

## 待验证依赖假设

- **部分验证，适配细节待核查**。核对 kondo-lib 发布源码 [Project 与产物映射](https://docs.rs/kondo-lib/0.9.0/src/kondo_lib/lib.rs.html#151-196)及[扫描迭代器与选项](https://docs.rs/kondo-lib/0.9.0/src/kondo_lib/lib.rs.html#374-503)。可独立取得产物目录建议，无需调用删除。Node 映射还会读取项目目录。公开扫描在首个类型命中后跳过子树，部分目录项和类型读取错误被忽略，不能单靠扫描结果证明类型完整。扫描选项可控制链接跟随和文件系统范围，未见按目录注入排除策略或只识别当前目录的公开入口。
- **默认清理风险**。[上游产物表](https://docs.rs/kondo-lib/0.9.0/src/kondo_lib/lib.rs.html#38-120)包含 Unreal 的 `Saved` 和 React Native 的 `android/build` 等路径。[Epic 目录说明](https://dev.epicgames.com/documentation/en-us/unreal-engine/unreal-engine-directory-structure)指出 Saved 包含自动保存文件。两者均未授予默认许可，见[许可矩阵](design/discovery.md#内置产物许可矩阵)。
- 确认发现适配前仍须逐类核查识别条件、映射中的额外访问和错误可见性，以及双平台链接行为。源码核查不表示版本已锁定或实测通过。
- **Cargo 部分验证**。[布局源码](https://docs.rs/cargo/0.91.0/src/cargo/core/compiler/layout.rs.html#137-194)在输出目录持有 `.cargo-lock`，例如 `target/debug`、`target/release` 或带目标平台的子目录。独立构建目录可能另有一把锁。锁随布局对象释放。[锁实现](https://docs.rs/cargo/0.91.0/src/cargo/util/flock.rs.html#339-360)在检测到 NFS 或部分不支持的环境下可能放弃加锁。该版本 Linux 使用 flock，Windows 使用 LockFileEx。双平台互斥效果、扫描范围外的锁、无锁布局和探测后新构建的风险仍待核验，不能据此承诺全程互斥。
- [Cargo 另一版布局源码](https://docs.rs/cargo/0.101.0/src/cargo/compiler/layout.rs.html#257-307)还使用 `.cargo-build-lock` 和 `.cargo-artifact-lock`，并可能共享持有 `.cargo-lock`。不能把单一文件名或排他持有当作通用前提。
- 双平台文件操作的证据与待验证边界见[平台安全与依赖选型](design/architecture.md#平台安全与依赖选型)。
