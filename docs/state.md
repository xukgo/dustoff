# 当前设计与验证状态

## 当前身份与基线

维护者已授权 P0–P6（见下方活动任务）。当前提交基线为 `60df876`（P5 交付），设计基线为 `c81a6c6`；工作区包含 P6 `daemon` 后台调度、信号退出与发布验证改动。

## 活动任务

- 授权：维护者 2026-12-16 授权实施 P0–P3，2026-12-17 陆续授权 P4、P5 与 P6（含 Linux `signal-hook 0.3.18` 与 Windows `Win32_System_Console`），范围与红线见根 [AGENTS.md](../AGENTS.md)。仅真实用户目录与未经请求的新提交/推送保持禁用。
- 进度：P0–P5 已准出并提交至 `60df876`。P6（`daemon` 及 `--dry-run` 调度循环、配置固定路径重载及失败暂停恢复、轮次内首次修改前逐字节配置比对、Linux `SIGINT`/`SIGTERM` 与 Windows `SetConsoleCtrlHandler`、Linux/Windows 发布构建与隔离冒烟检查）已实现，并通过双平台回归（Linux 1.94.0 与 1.90.0 各 383 项；Windows 原生 1.94.0 与 1.90.0 各 125 项单元与 21 项集成，0 忽略）及 V1 / P6 独立准出复核（PASS WITH NOTES；双平台发布产物独立对抗反例全部通过，保留 Windows 交互控制台按键及单目录逐叶子复核 $O(N^2)$ 已知记录）。
- 验证：测试与门禁的实测结果、覆盖映射与未测项见 [测试追踪](testing/traceability.md)。
- 第三轮复审：L-08、L-10、L-11、L-12 与 L-09 的 A、B 类已修复；L-09 C 类按维护者裁定 A′（[ADR-SAFE-050](adr/topics/safety.md#adr-safe-050)）实现。
- 第四轮复审（2026-12-17）：L-13（清单对象连续性，[ADR-SAFE-051](adr/topics/safety.md#adr-safe-051)）、L-14（保护范围传递，扩展 A′ 的适用范围）、L-15（挂载快照整体失败恢复为退出码 1）、L-16（mountinfo 必需字段完整性）已修复并有回归测试；Linux 测试 304 项通过（1.94 与 1.90）。
- 第五轮复审（2026-12-17）：L-17（保护证据按强度全序合并，[ADR-SAFE-052](adr/topics/safety.md#adr-safe-052)）、L-18（终端诊断唯一出口）与 A-01（保护依据按轮准备、配置快照不可变，[ADR-ENG-014](adr/topics/engineering.md#adr-eng-014)）已修复并有回归测试；Linux 测试 318 项通过（1.94 与 1.90）。
- 第六轮复审（2026-12-17）：L-19（非 Linux 的挂载快照占位值被公共发现逻辑当作真实观察，Windows 普通扫描根被拒绝）已修复，“没有快照”改为类型上的 `None`，比较收进 `Relations::confirm_mount`，Linux 核验不变；Linux 测试 323 项通过（1.94 与 1.90）；Windows 原生仍未验证。
- 第七轮（2026-12-17）：对第六轮修复后的受审工作区，独立逻辑复审 PASS WITH NOTES（L-19 已关闭，无 HIGH/CRITICAL）、架构审查 PASS WITH NOTES、代码简化审查 PASS WITH NOTES。收尾 S-01（删除挂载关系的不可命中去重）、S-02（别名直接迭代）与 L-20（校准 Windows 测试说明，树快照补文件内容比较）已通过最终定点验收（PASS WITH NOTES）。Windows 原生资格未通过，真实 procfs 故障与 btrfs 实机未验证。P0–P3 实现完成不等于 P3 双平台正式准出。
- Windows 清单首次发布方案 A 已实施。两版各连续 5 轮通过 98 项单元测试，另各通过 4 项集成和 30 次 CLI 日志轮转，未复现错误 5。P3 仍有下列资格缺口。
- Windows 专项（Task 2.1）：两版各 7 项集成通过，已验证长路径扫描、共享拒绝隔离、真实 Cargo 持锁与释放、双卷独立根、跨卷 Junction 和运行文件大小写冲突。
- Task 2.2 准出复核：P0 构建与入口、P1 预演日志故障降级已通过。维护者裁定按现有[发现契约](design/discovery.md#产物身份证据)修复跨项目建议冲突。P2 双平台回归及 P3 完整预演复核通过。计划见 [V1 分阶段实施计划](plans/active/V1-implementation.md)。
- P4（2026-12-17）已接通初始化与只读历史查询，并于 `26215b0` 提交；P5 真实单轮清理与准出复核于 `60df876` 提交。
- P6（2026-12-17 维护者授权）已实现并完成双平台回归：新增 `signals` 平台退出标志与单调等待、动态日志槽 `ActiveLogSlot`、首次修改前配置逐字节门控与 `daemon` 调度循环；Linux 与 Windows 发布可执行文件均通过 `--locked` 构建与隔离沙箱冒烟检查。

## 本轮实施缺口

以下缺口未关闭，相关能力不得标记为通过。明细与测试入口见测试追踪。

### 缺口清单

| 缺口 | 影响 | 处理 |
| --- | --- | --- |
| Windows 原生能力 | 预演与 P5 沙箱清理（Junction 保留、单链接只读重试与多硬链接只读选择性保留、共享冲突、长 Unicode 路径与最后链接计量）已通过；目录同步仍为空实现，未知重解析点仅有判定表覆盖 | 断电持久性和未知标签端到端行为不能据此签收 |
| Linux 特殊挂载 | 绑定挂载、跨挂载剪枝、候选内挂载边界实删保留及不同设备上复制日志与清单后的拒绝接管已实测 | btrfs 实机及真实 procfs 不可读未测 |
| 日志与删除故障的平台覆盖 | Linux 路径限定的系统调用注入已覆盖归属头同步、追加、清退失败及历史 `write` / 叶节点 `unlinkat` `EIO` | Windows 原生系统调用 `EIO` 注入与断电持久性未实测 |
| 构建锁覆盖范围 | Linux 与 Windows 默认布局已实测（含 `run` 下 `skipped_locked` 落盘） | 不外推到独立构建目录、无锁布局或探测后的新构建 |

## 关键决策清单

已细化[路径解析](design/api-contract.md#路径解析与配置快照)、[多根保护](design/discovery.md#扫描根与全局排除)和[目录豁免](design/discovery.md#嵌套项目与发现剪枝)，已明确[跨轮路径授权](design/discovery.md#跨轮扫描根授权)，已确定[单次运行退出码](design/api-contract.md#单次运行退出码)，已确认[daemon 调度](design/api-contract.md#daemon-首轮与轮间等待)。已确认[逐条追加历史](design/observability.md#历史追加成功判据)与[日志故障停止清理](design/observability.md#运行日志失效与恢复)。运行日志采用[标准库写入与轮转](adr/topics/engineering.md#adr-eng-013)。同一实际日志目录的任务遵守[整轮互斥](design/architecture.md#日志目录互斥)。竞争时[仅向标准错误输出告警](design/observability.md#轮次锁竞争告警)。真实轮次按[历史文件互斥](design/architecture.md#历史文件互斥)取得第三把锁。查询采用[非阻塞共享锁](design/architecture.md#历史查询共享锁)。[审计路径无法无损表示](design/cleanup-safety.md#审计路径可表示性)时跳过受影响候选。[历史文件缺失](design/api-contract.md#历史查询结果)返回带缺失标志的空结果。[历史汇总](design/observability.md#历史汇总口径)单列锁拦截，排除在清理尝试之外。[历史记录](design/observability.md#历史记录字段)保留 FRD 九字段。[内部 Junction](design/cleanup-safety.md#windows-内部-junction) 保留入口并选择性清理。其他决策见[决策索引](adr/index.md)。

## 可实施规格准出检查

L3 已按 V1 范围复核八项门禁，原始 FRD 格式告警仍保留，实施范围见活动任务。以下是设计检查，不代表产品实测或编码授权。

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

当前无活跃设计阻塞项。2026-12-17 P4 独立准出复核发现的 P4-01（九字段严格类型校验）、P4-02（持锁尾行及行界逐次复核；Windows 强制锁同时阻止不截断的外部原地覆写）与 P4-03（错误原因与 `[measurement_incomplete]` 独立校验）已按既有契约修复，并通过双平台回归与再次独立准出复核，见[测试追踪](testing/traceability.md#p4-独立准出复核)。

跨项目建议冲突已于 2026-12-17 按现有契约修复并关闭。验证范围见[测试追踪](testing/traceability.md#检查执行结果)。

Windows 清单发布已于 2026-12-17 按[ADR-SAFE-051](adr/topics/safety.md#adr-safe-051)裁定并完成专项回归。首次失败仍停止本进程日志修改，不重试。

R01 已由维护者裁定为方案 B（持久清单），决议记录为 [ADR-SAFE-048](adr/topics/safety.md#adr-safe-048)，契约见 [运行日志归属与轮转](design/observability.md#运行日志归属与轮转)。下表保留三个选项的对比作为决议依据。真实清理仍须通过下列验证。

### R01 保留策略选项

| 选项 | 做法 | 利弊 |
| --- | --- | --- |
| A 专用子目录 | 轮转文件集中于 Dustoff 创建的子目录，仅在该目录内按编号管理 | 边界直观；目录内文件仍须证明归属，否则与 B 同样需要登记 |
| B 持久清单 | 记录 Dustoff 创建的每个轮转文件身份，保留与删除只针对清单内对象 | 归属证明最严格；新增持久格式与清单维护 |
| C 维持单代并停止 | 不做保留清理，存在轮转文件即停止轮转，日志降级直至人工清理 | 无新增格式、无删除风险；长期运行后日志不可用 |

### L-01 活动日志归属证据

维护者已于 2026-12-16 裁定采用内容归属头（清单格式升级到版本 2），决议见 [ADR-SAFE-048](adr/topics/safety.md#adr-safe-048)，契约见[归属头](design/observability.md#归属头)。已实现并有回归测试；不再是阻断项。残留风险：归属头可被能读取日志的本地用户复制，Windows 目录同步与硬链接语义未原生验证，均记入[缺口清单](testing/traceability.md#缺口清单)。

### L-09 C 类：绑定挂载来源与受保护祖先

维护者于 2026-12-16 裁定采用方案 A′：Linux 读取 `/proc/self/mountinfo`（标准库与既有依赖，不新增 crate），只用它辅助证明扫描入口与配置保护范围的关系；不是对象身份证明，不遍历受保护子树，不建通用挂载拓扑框架。决议见 [ADR-SAFE-050](adr/topics/safety.md#adr-safe-050)，契约见[绑定挂载别名保护](design/discovery.md#绑定挂载别名保护)。已实现并有回归测试，不再是阻断项。

#### L-09 C 类方案比较

保留五个选项的对比作为决议依据。A′ 是 A 的收紧版本：只在扫描根入口使用，别名经既有入口核验，快照失败时的范围与退出码有明确判据。

| 方案 | 做法 | 利弊 |
| --- | --- | --- |
| A′ 采用 | 读取 `/proc/self/mountinfo` 推导别名入口，按既有由外向内核验判定保护；快照整体失败为整体失败（退出码 1，2026-12-17 修订），单根不一致只停该根（局部，2）；适用范围由第四轮扩展到递归发现与候选评估 | 能封闭 C；独立设备与 btrfs 子卷不受影响；新增 procfs 运行时依赖与能力边界（仅本命名空间可见挂载） |
| A 枚举其他可见路径 | 同上，未限定失败范围与核验 | A′ 的前身 |
| B 记为残留风险 | 不新增能力 | C 仍可能把受保护内容列为可清理 |
| C 仅用 `statx` 启发式 | 与父目录同设备的挂载根按位置无法核实处理 | 跨设备绑定完全漏过，同设备合法绑定被误伤 |
| D 拒绝来源非整设备的挂载 | 第 4 字段不为 `/` 的挂载上的根一律隔离 | 误伤 btrfs 子卷等正常独立挂载 |

残留与未验证：只覆盖本进程挂载命名空间内可见的挂载，“没有找到别名”不等于“不存在别名”；保护在全部配置范围之外时维持既有设计；Windows 无对应机制，未改动；“mountinfo 不可读”的端到端用例（在真实命名空间中覆盖 `/proc/self/mountinfo`）未执行，仅有进程内合成快照验证，见[缺口清单](testing/traceability.md#缺口清单)。

## 已知产品与验证限制

| 决策时机 | 问题与影响 |
| --- | --- |
| 真实清理启用前 | 两平台已在沙箱验证[历史文件互斥](design/verification.md#历史文件互斥)、[多读者与读写竞争](design/verification.md#历史查询共享锁)、同一持锁句柄读写、硬链接和路径替换。接入真实候选后仍须验证修改前及追加前的时序。 |
| 发现适配验收前 | 按[许可矩阵](design/discovery.md#内置产物许可矩阵)逐类验证映射、证据失效和跨项目冲突。锁定版 23 类映射、Node 两个分支、跨轮证据失效及跨项目冲突已验证，升级时重新核对。 |
| 真实删除启用前 | 已确认[可信本地目录前提](design/requirements.md#本地文件系统信任边界)。按[平台安全要求](design/architecture.md#平台安全与依赖选型)验证可检测替换、越界、链接与重试保护，尤其是 Windows 不穿越目标识别 Junction 及其映射变化的能力。 |
| 真实清理启用前 | [运行日志](engineering/build-and-release.md#信号运行日志与错误处理)已完成清单与轮转回归。已用沙箱核对开始和结果日志失败，真实模式仍须补齐两平台[写入失败阻断](design/verification.md#运行日志失效与恢复)、[轮转与恢复](design/verification.md#退出信号与运行日志)及多进程竞争。 |
| 规模数据、资源事故或独立审查证据出现时 | 运行日志清单的记录集合驻留内存，写回另有缓冲，异常超长字符串仍消耗资源。已作为已知工程限制保留，不视为已解决。见 [运行日志归属与轮转](design/observability.md#运行日志归属与轮转)。 |

## 待验证依赖假设

- **部分验证，适配细节待核查**。核对 kondo-lib 发布源码 [Project 与产物映射](https://docs.rs/kondo-lib/0.9.0/src/kondo_lib/lib.rs.html#151-196)及[扫描迭代器与选项](https://docs.rs/kondo-lib/0.9.0/src/kondo_lib/lib.rs.html#374-503)。可独立取得产物目录建议，无需调用删除。Node 映射还会读取项目目录。公开扫描在首个类型命中后跳过子树，部分目录项和类型读取错误被忽略，不能单靠扫描结果证明类型完整。扫描选项可控制链接跟随和文件系统范围，未见按目录注入排除策略或只识别当前目录的公开入口。
- **默认清理风险**。[上游产物表](https://docs.rs/kondo-lib/0.9.0/src/kondo_lib/lib.rs.html#38-120)包含 Unreal 的 `Saved` 和 React Native 的 `android/build` 等路径。[Epic 目录说明](https://dev.epicgames.com/documentation/en-us/unreal-engine/unreal-engine-directory-structure)指出 Saved 包含自动保存文件。两者均未授予默认许可，见[许可矩阵](design/discovery.md#内置产物许可矩阵)。
- 确认发现适配前仍须逐类核查识别条件、映射中的额外访问和错误可见性，以及双平台链接行为。源码核查不表示版本已锁定或实测通过。
- **Cargo 部分验证**。[布局源码](https://docs.rs/cargo/0.91.0/src/cargo/core/compiler/layout.rs.html#137-194)在输出目录持有 `.cargo-lock`，例如 `target/debug`、`target/release` 或带目标平台的子目录。独立构建目录可能另有一把锁。锁随布局对象释放。[锁实现](https://docs.rs/cargo/0.91.0/src/cargo/util/flock.rs.html#339-360)在检测到 NFS 或部分不支持的环境下可能放弃加锁。该版本 Linux 使用 flock，Windows 使用 LockFileEx。已验证双平台默认布局下的实际持锁拦截。扫描范围外的锁、无锁布局和探测后新构建的风险仍待核验，不能据此承诺全程互斥。
- [Cargo 另一版布局源码](https://docs.rs/cargo/0.101.0/src/cargo/compiler/layout.rs.html#257-307)还使用 `.cargo-build-lock` 和 `.cargo-artifact-lock`，并可能共享持有 `.cargo-lock`。不能把单一文件名或排他持有当作通用前提。
- 双平台文件操作的证据与待验证边界见[平台安全与依赖选型](design/architecture.md#平台安全与依赖选型)。
