# 测试追踪与实测快照

> **Scope** 设计要求到测试入口的映射、当前源码的实测快照、覆盖缺口与依赖资格现状。
> **Not Covered** 验收预期本身见 [验收规格](../design/verification.md)；历史批次执行流水不保留，交 Git。
> **Source of Truth** 本页只记录当前源码与最近一次实测结果。测试层标记：U 单元，I 集成或端到端，R 原生平台。

## 历史复审报告

历次复审验收表原文见[复审修复验收记录（2026-12-17）](reports/verification-repair-rounds-2026-12-17.md)。

## 实测快照

当前源码快照对应 `0c687dc`（P6 交付）。下列准出复核分节保留各阶段的日期与当时验证范围；阶段复核记录不替代当前覆盖缺口。

### 实测基线

| 项目 | 当前值 |
| --- | --- |
| 基线提交 | `0c687dc`（P6 / V1 交付）；设计基线 `c81a6c6` |
| 实施范围 | P0–P6，配置与预演、`init`、`history`、审计写作端、受限永久删除与真实单轮 `dustoff run`、`daemon` 后台调度及发布交付检查 |
| 执行环境 | Ubuntu 24.04 系统，内核 5.15.0-198-generic，x86_64，远程 devspace 工作区 |
| 日常稳定版 | `rustc 1.94.0`（stable） |
| 最低支持版 | `rustc 1.90.0`（MSRV，`rust-version = "1.90.0"`） |
| 默认工具链 | nightly（仅作环境默认，未作为验收依据） |
| 交叉编译目标 | `x86_64-pc-windows-gnu`（只证明编译与静态检查，不代表 Windows 原生行为） |

### 检查执行结果

| 检查命令 | 平台与工具链 | 结果 |
| --- | --- | --- |
| `cargo fmt --all --check` | Linux，stable 1.94.0 | 通过 |
| `cargo +1.94.0 clippy --locked --all-targets -- -D warnings` | Linux，stable 1.94.0 | 通过 |
| `cargo +1.94.0 clippy --locked --all-targets --target x86_64-pc-windows-gnu -- -D warnings` | 交叉 Windows，stable 1.94.0 | 通过（仅静态检查） |
| `cargo +1.94.0 test --locked` | Linux，stable 1.94.0 | 通过：单元 180，初始化与历史 7，CLI 预演集成 29，P5 真实清理集成 9，P6 daemon 集成 7，回归 29，第二轮及后续修复 25，访问轨迹 6，绑定挂载 27，归属清单 55，验证缺口 9，共 383 通过、0 忽略。Windows 集成单独执行 |
| `cargo +1.90.0 test --locked` | Linux，MSRV 1.90.0 | 通过：383（同上分布，0 忽略） |
| `cargo +1.90.0 build --locked` | Linux，MSRV 1.90.0 | 通过 |
| `cargo +1.94.0 build --release --locked` | Linux，stable 1.94.0 | 通过（并完成隔离冒烟检查） |
| `cargo +1.94.0 build --release --locked --target x86_64-pc-windows-gnu` | 交叉 Windows，stable 1.94.0 | 通过（并在原生 Windows 沙箱完成冒烟检查） |
| 锁定依赖交叉构建单元测试、history 与 windows_reparse，原生串行执行 | Windows AMD64 NTFS，Rust 1.94.0 / 1.90.0 GNU | 各 125 项单元、6 项初始化与历史集成、15 项 Windows 专项集成通过（共 146 项，0 忽略） |
| `cargo +1.94.0 tree --locked` | Linux | 依赖图中无 tokio |
| `git diff --check` 与新增未跟踪文件空白检查 | 仓库 | 通过 |
| `check-docs.mjs . --strict-warnings --check-code-refs` | 文档 | 0 错误；1 告警为 `docs/frd.md` 末尾空行（原始 FRD，受保护）；1 建议为 `docs/design/verification.md` 超软预算 |

### 准出复核（2026-12-17）

- P0 双版本构建通过。Linux 帮助和版本命令前后沙箱快照一致，Windows 两版在空沙箱中执行后无新增文件。
- P1 Linux 在真实预演子进程中按路径注入 `EIO`，核对轨迹确实命中。归属头 `fsync` 失败保留声明，重启后按令牌核验恢复。活动日志 `write` 失败不改变日志和清单。清退 `unlink` 失败保留登记及文件，下次启动按保留数量清退。三种场景均告警并返回 0。
- P2 `locked_mapping_is_checked_*` 逐项检查锁定版本的 23 类标志及两种 Node 映射，`a_new_round_requires_*` 验证 Cargo、Node、CMake 证据失效后下一轮拒绝。
- P2 跨项目反例在修复前同时报告未许可与可清理，修复后用 Linux 发布版复跑原夹具，两条路径各报告一次未许可，候选和预计释放量均为零。两平台的 `cross_project_*` 覆盖 SBT/Cargo 与 React Native/CMake。Linux 另验证独立根顺序、绑定别名、子项目剪枝、阈值、标记、构建锁及证据故障。Windows 两版分别交换内外根顺序，另验 SBT 的 20 天覆盖和首条精确规则显式 2 天。
- P3 合格、正常跳过、局部失败与整体失败均已有双平台 CLI 证据。P0–P3 预演准出通过，剩余平台限制见[缺口清单](#缺口清单)。

### P4 初始化与审计（2026-12-17）

- 两平台以独立 CLI 验证默认和相对配置路径、空根模板、覆盖前保留旧配置、硬链接与重定向拒绝。历史缺失、空文件、繁忙、损坏分别核对退出码与输出。1000 条记录按默认、限量、全部及零明细查询均保留全文件汇总。Linux 发布版另用 strace 核对缺失与已有文件查询，无写打开或新建动作，共享锁在标准输出前释放。
- 两平台用已知结果验证独立进程仅共享历史时的读写与写写竞争。第三把锁竞争释放前两把锁，不初始化日志。持锁句柄读取跨块尾行，追加时才补换行，坏尾行原样保留。逐项验证六状态、计量标记、运行日志轮转、开始及结果事件故障、对象替换和新增硬链接。短写、零进度、结果不明和中途读取失败由受控读写接口验证。
- 真实清理、真实删除后的审计缺口和调度恢复属于后续阶段。查询逐行解析，默认仅保留最近 20 条有效明细。展示全部时需保留全部有效记录，超长单行或尾行仍占用相应内存。

### P4 独立准出复核

2026-12-17 首次复核发现 P4-01～P4-03 三项审计问题；按[既有契约](../state.md#design-blocker)统一修复并补充回归后，再次独立准出复核通过：Linux 两版各 354 项与 Windows 两版各 112 项单元、14 项集成均通过（0 忽略），Linux 发布版与 Windows 双版本独立 CLI 反例复测全部符合预期。

| 编号 | 条件与对照 | 复核结论与证据 |
| --- | --- | --- |
| P4-01 | 九字段严格类型与取值校验（对象形式状态/来源、含 NUL 路径、非法闰日/毫秒时间戳、缺键/重复键/多键、失败或锁拦截带非零释放字节），对照合法九字段记录 | 已修复并复核通过：`history::tests::strict_record_shape_and_reason_rules`、`history::audit::tests::invalid_tail_and_invalid_outcomes_are_rejected_without_writing`、Linux 发布版（15 项非法 + 3 项正例）与 Windows 两版 CLI 均退出 2、总计 0 且 `incomplete=true`；写入端拒绝该坏尾行并保留原文 |
| P4-02 | 持锁后与写入前尾行及行界逐次核验（Linux 外部句柄等长改写末行换行为空格；Windows 不截断的外部句柄覆写） | 已修复并复核通过：Linux 经 `equal_length_tail_change_is_rejected_before_append` 与 `candidate_append_rechecks_an_equal_length_changed_tail` 确认在开始前与追加前停止并保留原文；Windows 经 `candidate_mandatory_lock_blocks_external_equal_length_overwrite` 确认强制锁返回错误 33 阻止外部覆写，且持锁句柄行界失配时停止追加 |
| P4-03 | 错误摘要与 `[measurement_incomplete]` 独立校验（无原因的 `unknown`、`failed`、`partial` 及非法标记前缀），对照合法含原因记录 | 已修复并复核通过：写入端 `Journal::append` 在落盘前拒绝并保留空文件，进入粘性停止；Linux 发布版与 Windows 两版 CLI 对非法记录均退出 2 且不计入有效统计，合法带原因的 `unknown` 退出 0 且 `incomplete=true` |

### P6 后台调度、信号重载与发布冒烟（2026-12-17）

- Linux 双版本（1.94.0 与 1.90.0）：`tests/p6_daemon.rs` 7 项端到端用例、单元 `signals::tests::monotonic_wait_cancels_promptly_on_quit_and_prioritizes_quit_at_expiry`、`config::tests::check_interval_and_raw_bytes_are_preserved_in_snapshot`、`execute::tests::before_first_modify_stops_cleanly_without_deleting_anything` 全部通过（全量各 383 项，0 忽略）。覆盖：首轮立即执行、等待期释放全部轮次锁并可由独立 `run --dry-run` 接入、`SIGTERM` 与 `SIGINT` 中断 `24h` 等待并正常退出 `0`、`/proc/<pid>/status` 验证不捕获 `SIGHUP`（仅捕获 `SIGINT`/`SIGTERM`）、配置重载失败暂停清理且不降级为预演、恢复有效配置后生效新排除与新间隔、`daemon --dry-run` 重载保持只读、相对路径配置与原子替换、锁竞争下更新 `check_interval` 并继续调度，以及历史路径在轮次间切换。
- Windows 双版本（1.94.0 与 1.90.0）：125 项单测（含 `windows_console_handler_installs_and_reads_global_quit_flag`）与 15 项 `windows_reparse`（新增 `daemon_rejects_empty_config_on_startup_without_side_effects` 与 `daemon_runs_immediately_releases_locks_and_reloads_on_ntfs`）通过（共 146 项，0 忽略）。
- 双平台发布构建与隔离冒烟：`target/release/dustoff`（Linux）与 `target/x86_64-pc-windows-gnu/release/dustoff.exe`（Windows，SHA-256 校验后在 `F:\RemoteAgentTemp` 运行）均通过 `--help`、`--version`、`init` 与空扫描根 `run --dry-run` 隔离冒烟检查。

### P6 / V1 独立准出复核（2026-12-17）

**审查结论：PASS WITH NOTES（准予完成 V1 P0–P6 全部阶段收尾交付；保留既有环境与工程边界说明）。**

| 审查项 | 条件与对抗复现 | 复核结果 |
| --- | --- | --- |
| 启动校验零副作用 | Linux 与 Windows 发布版分别以盘符/根目录（`/`、`D:/`）、`~`、`check_interval = "0s"`、`safety_cooldown = "59s"` 启动 `daemon` 与 `daemon --dry-run` | 全部以退出码 `1` 拒绝且零日志目录、零数据锁或历史创建 |
| 轮次内逐字节门控（真实发布版） | Linux 发布版通过 `strace` 轨迹证明 `config.toml` 在启动与每个候选修改前均独立重开核验（2 候选共 ≥ 3 次）；在首次修改前与删除中途分别以等长同修改时间注释替换 | 首次修改前替换使 `a-rs`/`b-rs`/`c-rs` 全部保留且历史为 0 条；`a-rs` 已开始删除后替换使 `a-rs` 完成记录 1 条，随后 `b-rs`/`c-rs` 立即停止并保持不变 |
| 预演与真实 `daemon` 重载恢复 | Linux 发布版 `daemon --dry-run` 经历非法 TOML 后恢复合法配置并用 `SIGINT` 退出；Windows 发布版（`dustoff-release.exe`）相对 `-c conf\config.toml` 首轮清退单链接只读文件并保留内部 Junction，损坏配置暂停清理后再恢复生效 | 两平台均通过：预演重载保持零删除零历史、`SIGINT` 退出 `0`；Windows 故障暂停与恢复符合契约；同时实测记录单扁平目录含 6000 文件时逐叶子复核 $O(N^2)$ 遍历耗时较长（1500 文件可于 8s 内正常完成）的工程特性 |

### P5 受限删除与真实清理（2026-12-17）

- Linux 双版本（1.94.0 与 1.90.0）：`tests/p5_real_run.rs` 9 项集成用例、单元 `platform::delete::tests`、`execute::tests` 与 `evaluate::tests::evaluate_all_skips_both_overlapping_candidates_and_keeps_independent` 全部通过（全量各 363 项，0 忽略）。覆盖：`exclude_paths` / `.noclean` 选择性清理、`unshare -Urm` 绑定挂载边界保护与多独立扫描根、共享硬链接最后链接计量（成功只计一次；部分失败记 0 且退出 2）、候选中运行文件（`history.jsonl`、`dustoff.lock`、`config.toml`、`dustoff.log`、`dustoff-log.lock`）保留、真实 `cargo build` 持锁记录 `skipped_locked`、锁竞争退出 0 不删、运行日志目录占用退出 1、历史追加 `EIO` 停止后续候选退出 1、`unlinkat` `EIO` 记为 `unknown`（带 `[measurement_incomplete]` 且退出 2，继续处理独立候选）、符号链接/未计划条目/新标记竞态，以及清理后 `run --dry-run` 只读回归。
- Windows 双版本（1.94.0 与 1.90.0）：121 项单测与 13 项 `windows_reparse`（新增 5 项真实 `run` 用例）与 6 项 `history` 原生通过（0 忽略）。覆盖：NTFS 句柄步进防穿透、内部 Junction 保留及映射目标变化拦截（`execute::tests::junction_target_change_between_planning_and_execution_is_refused`）、单链接只读属性清除/重试删除、失败后恢复与新硬链接阻止恢复（`platform::delete::tests`）、多硬链接只读文件选择性保留（`Status::Cleaned` 且外部哨兵只读位不变）、共享冲突（`ERROR_SHARING_VIOLATION`）不清除只读位、真实 Cargo 构建锁记为 `skipped_locked`、长 Unicode 路径（>260）与跨候选共享硬链接最后链接单次计量。

### P5 独立准出复核（2026-12-17）

**审查结论：PASS WITH NOTES（准予进入 P5 交付收尾；保留既有平台已知限制，P6 仍待另行授权）。**

| 审查项 | 条件与对抗复现 | 复核结果 |
| --- | --- | --- |
| 审计路径与叶子编码边界 | Linux 发布版在同轮混合非法 UTF-8 候选根、字面 `U+FFFD` 候选根与含非法字节叶子的合法候选 | 非法 UTF-8 候选跳过不删且不写历史（退出 2）；字面 `U+FFFD` 与含非 UTF-8 叶子候选正常删除并入账 |
| 候选内多硬链接与外指符号链接 | 候选内双硬链接（100,000 B）配外指哨兵文件的符号链接 | 仅删符号链接本身，哨兵内容不变，释放量精确计 100,000 B |
| `ENOENT` vs `EIO` 分类及日志中途故障 | `strace` 注入 `unlinkat` `ENOENT`、`dustoff.log` 中途 `write` `EIO` | `ENOENT` 归入 `failed`（无 `[measurement_incomplete]`，退出 2）；日志中途 `EIO` 在退出前阻断后续候选（退出 1） |
| 损坏/无换行历史尾行衔接 | Linux 发布版与 Windows 双版本（1.94.0 / 1.90.0）分别以损坏无换行尾行与合法无换行尾行触发真实 `run` | 损坏尾行在删除前拒绝并保留原文（退出 1）；合法无换行尾行自动补换行追加、Windows 下同步验证 `custom_rules` + `exclude_paths` + Junction 保留 + 单链接只读重试清除，随后 `history --all --json` 与 `run --dry-run` 均通过 |

### Windows 原生复核（2026-12-17）

MinGW 交叉构建后核对压缩包和程序 SHA-256，在独立 NTFS 沙箱内串行执行。两版 `manifest::tests` 各 18 项通过，含目标抢占、长 Unicode 路径身份连续性与共享冲突。P4 工作区各一轮全量单测和 14 项集成均通过，含跨项目冲突、普通根和三个 Junction 用例。

Task 2.1 两版均用对应的官方 Windows GNU 工具链（发行清单 SHA-256 校验后在沙箱展开）。`long_unicode_project_path_*` 超长项目完整报告 64 KiB。`sharing_denial_*` 拒绝读取构建锁时退出 2，只计独立候选，关闭句柄后两者均可清理。`real_cargo_build_blocks_*` 在真实离线构建持锁时跳过且估算为零，释放后重新回拨夹具时间，候选恢复。首次夹具读取已锁定的空文件遇错误 33，改以零长度确定空内容，非空文件逐字节比较。

双版本外部 CLI 专项：通过 `GetFileInformationByHandle` 查询两个普通 NTFS 沙箱目录，卷序列号分别为 378014295、2526938378，非零只描述现场。两卷同名 Cargo 项目各 8、16 KiB，双根正反序均为 24 KiB，排除第二卷目标及仅经跨卷 Junction 可达时均为 8 KiB。核对夹具内容、修改时间和属性，未写历史。历史路径与日志轮转名 `DUSTOFF.LOG.1` 冲突时退出 1，哨兵文件保留，日志目录未增加文件。

首次发布方式的独立交错对照见 [ADR-SAFE-051](../adr/topics/safety.md#adr-safe-051)。既有目标、抢占、目录、硬链接、Junction 均拒绝覆盖。普通符号链接夹具创建因权限不足返回 1314，未验证。

两版真实 CLI 各执行 31 次 `run --dry-run`，首次创建后每轮将已登记活动日志扩至 1,100,000 字节，触发 30 次轮转。核对退出码 0、版本 2、活动令牌、递增编号、无 pending、保留最新两份的数量和登记长度、无临时清单及历史文件。未复现错误 5，未验证断电持久性。

## 要求到测试入口映射

按能力领域组织。每行列出设计主题、测试入口、层次与状态。状态只表示当前实测结论，“已覆盖”不等于全部场景。

### 领域映射表

| 能力领域 | 设计主题 | 测试入口 | 层次 | 状态 |
| --- | --- | --- | --- | --- |
| 配置解析、默认值、路径展开与绝对路径 | [api-contract](../design/api-contract.md#路径解析与配置快照) | `src/config.rs` 单元；`tests/cli_dry_run.rs` 缺失显式配置用例 | U、I | 已覆盖 |
| 扫描根准入（磁盘根、主目录） | [扫描根准入](../design/api-contract.md#扫描根准入) | `src/config.rs` 单元 | U | 已覆盖 |
| 配置校验（未知字段、时长下限、标记名、自定义规则） | [配置校验](../design/api-contract.md#配置校验) | `src/config.rs` 单元；`tests/cli_dry_run.rs` 非法配置用例 | U、I | 已覆盖 |
| 单次运行退出码（0、1、2 的判定） | [单次运行退出码](../design/api-contract.md#单次运行退出码) | `tests/cli_dry_run.rs` 中配置无效、根不存在、审计路径、权限拒绝用例 | I | 已覆盖（Linux） |
| 单实例锁与日志目录锁的竞争（跨进程） | [日志目录互斥](../design/architecture.md#日志目录互斥) | `tests/cli_dry_run.rs` 中持锁进程用例（`flock(1)` 同步就绪） | I | 已覆盖（Linux） |
| 锁访问被拒与锁路径为链接 | [轮次锁竞争告警](../design/observability.md#轮次锁竞争告警) | `src/lock.rs` 单元；`tests/cli_dry_run.rs` 权限拒绝用例 | U、I | 已覆盖（Linux） |
| 运行日志写入、截断、保留与轮转安全 | [运行文件写入与硬链接](../design/observability.md#运行文件写入与硬链接) | `src/runlog.rs` 单元；`tests/review_regressions.rs` 轮转与身份用例；`tests/cli_dry_run.rs` 打开失败降级用例 | U、I | 已覆盖（Linux）；Linux 已注入同步、写入和清退错误 |
| 内置许可矩阵与类型映射 | [内置产物许可矩阵](../design/discovery.md#内置产物许可矩阵) | `src/license.rs`、`src/project.rs` 单元（23 类逐类映射）、`cross_project_*` 集成 | U/I/R | 已覆盖 |
| 产物身份证据（Cargo、Node、CMake） | [产物身份证据](../design/discovery.md#产物身份证据) | `src/license.rs` 单元；未许可用例 | U、I | 已覆盖 |
| 自定义规则语法与首条命中 | [自定义规则授权](../design/discovery.md#自定义规则授权) | `src/rules.rs` 单元；`tests/cli_dry_run.rs` 规则用例 | U、I | 已覆盖 |
| 仅通配命中不授权 Closed 内置 | [内置产物许可与多级路径](../design/discovery.md#内置产物许可与多级路径) | `tests/cli_dry_run.rs` 精确与通配用例 | I | 已覆盖 |
| 全局排除与豁免标记（项目根与候选内） | [扫描根与全局排除](../design/discovery.md#扫描根与全局排除)、[选择性清理与豁免标记](../design/cleanup-safety.md#选择性清理与豁免标记) | `tests/cli_dry_run.rs` 排除与标记用例 | I | 已覆盖 |
| 嵌套项目发现与扫描根顺序无关 | [嵌套项目与发现剪枝](../design/discovery.md#嵌套项目与发现剪枝) | `tests/cli_dry_run.rs` 嵌套与顺序用例 | I | 已覆盖 |
| 深层修改时间与候选级活跃度 | [活跃度与预演估算](../design/cleanup-safety.md#活跃度与预演估算) | `tests/cli_dry_run.rs` 深层新文件用例 | I | 已覆盖 |
| 阈值继承顺序（自定义、类型覆盖、全局） | [候选合并与阈值继承](../design/discovery.md#候选合并与阈值继承) | `src/evaluate.rs` 单元 | U | 已覆盖 |
| 符号链接与候选为链接不被跟随 | [需求边界](../design/requirements.md#产品范围与非目标) | `tests/cli_dry_run.rs` 符号链接用例（Linux） | I、R 待补 | 已覆盖（Linux） |
| 活跃构建锁探测 | [活跃构建锁](../design/cleanup-safety.md#活跃构建锁) | `tests/cli_dry_run.rs` 和 `tests/windows_reparse.rs` 的真实 `cargo build` 持锁用例 | I、R | Linux 与 Windows 默认布局通过 |
| 硬链接最后链接计量 | [硬链接与释放量](../design/cleanup-safety.md#硬链接与释放量) | `src/evaluate.rs` 单元；`tests/cli_dry_run.rs` 硬链接用例 | U、I | 已覆盖（Linux） |
| 选择性保留与运行文件保护 | [运行文件与清理范围重叠](../design/cleanup-safety.md#运行文件与清理范围重叠) | `tests/cli_dry_run.rs` 运行文件用例 | I | 已覆盖（Linux） |
| 审计路径可表示性 | [审计路径可表示性](../design/cleanup-safety.md#审计路径可表示性) | `tests/cli_dry_run.rs` 非 UTF-8 路径用例 | I | 已覆盖（Linux） |
| 预演不修改产物树，不创建历史 | [需求边界](../design/requirements.md#产品范围与非目标) | `tests/cli_dry_run.rs` 前后快照比较用例 | I | 已覆盖（Linux） |
| 上游标记与后缀规则（kondo-lib 0.9.0） | [项目发现与上游复用](../design/discovery.md#项目发现与上游复用) | `src/project.rs` 精确标记与后缀单元（与上游 `FILE_*` 常量逐项核对） | U | 已覆盖；已逐类预演 |
| Node 额外路径（React Native、Angular）不因上游建议而授权 | [内置产物许可矩阵](../design/discovery.md#内置产物许可矩阵) | `tests/verification_gaps.rs` | I | 已覆盖（Linux） |
| 硬链接跨候选计量（真实临时文件） | [硬链接与释放量](../design/cleanup-safety.md#硬链接与释放量) | `tests/verification_gaps.rs` 共享硬链接用例 | I | 已覆盖（Linux） |
| 发现阶段跨挂载剪枝 | [发现阶段的挂载边界](../design/discovery.md#发现阶段的挂载边界) | `tests/verification_gaps.rs`（`unshare -Urm` 与普通目录对照） | I | 已覆盖（Linux） |
| 初始化和配置保护 | [初始化](../design/api-contract.md#配置路径与初始化) | `tests/history.rs`、`src/platform/checked_file.rs` | U、I、R | 双平台通过 |
| 共享锁和全文件统计 | [查询结果](../design/api-contract.md#历史查询结果) | `tests/history.rs`、`src/history.rs` | U、I、R | 双平台通过 |
| 三锁、开始事件与逐条追加 | [追加确认](../design/observability.md#历史追加成功判据) | `src/runner/audit.rs`、`src/history/audit.rs` | U、R | 双平台已知结果通过 |
| 命令分流与启动校验 | [命令分流](../design/api-contract.md#命令分流与生命周期) | `tests/cli_dry_run.rs` 启动失效校验；`tests/p6_daemon.rs`、`tests/windows_reparse.rs` | I、R | 双平台全部子命令已接通并通过 |
| daemon 调度、等待释放锁、信号退出与配置重载 | [daemon 首轮与轮间等待](../design/api-contract.md#daemon-首轮与轮间等待)、[配置失效与恢复](../design/api-contract.md#daemon-配置失效与恢复)、[轮次内配置变化](../design/api-contract.md#轮次内配置变化) | `src/signals.rs`、`src/config.rs`、`src/execute.rs` 单元；`tests/p6_daemon.rs`；`tests/windows_reparse.rs` | U、I、R | Linux 端到端及 Windows 首轮/重载/处理器注册通过（Windows 交互控制台 `Ctrl+C` 按键见缺口） |
| 受限永久删除、选择性清理与临删复核 | [评估与执行交接](../design/cleanup-safety.md#评估与执行交接)、[重叠候选与删除前复核](../design/cleanup-safety.md#重叠候选与删除前复核) | `src/platform/delete.rs`、`src/execute.rs`、`src/evaluate.rs` 单元；`tests/p5_real_run.rs`、`tests/windows_reparse.rs` | U、I、R | 双平台沙箱通过 |
| 硬链接最后链接实际释放计量与 `unknown` 归并 | [硬链接与释放量](../design/cleanup-safety.md#硬链接与释放量)、[删除结果未知](../design/observability.md#清理结果与成功次数) | `tests/p5_real_run.rs`（含 `unlinkat` `EIO` 注入）；`tests/windows_reparse.rs` | I、R | 双平台沙箱通过 |
| Windows 只读单次重试、恢复与多链接保留 | [Windows 只读重试与硬链接](../design/cleanup-safety.md#windows-只读重试与硬链接) | `src/platform/delete.rs` 单元；`tests/windows_reparse.rs` 原生集成 | U、R | Windows 两版沙箱通过 |
| 真实轮次运行日志与历史追加失败阻断 | [运行日志失效与恢复](../design/observability.md#运行日志失效与恢复)、[历史追加成功判据](../design/observability.md#历史追加成功判据) | `src/execute.rs`、`src/runner/audit.rs` 单元；`tests/p5_real_run.rs`（`write` `EIO` 注入与日志阻塞） | U、I | Linux 通过 |
| 默认配置位置与相对 `XDG_CONFIG_HOME` 拒绝 | [配置路径与初始化](../design/api-contract.md#配置路径与初始化) | `tests/cli_dry_run.rs` 默认位置与相对路径用例（沙箱 HOME） | I | 已覆盖（Linux） |
| 扫描根别名与不可核验主目录 | [扫描根准入](../design/api-contract.md#扫描根准入) | `tests/review_regressions.rs` 主目录别名用例；`tests/cli_dry_run.rs` 不可核验主目录用例 | I | 已覆盖（Linux） |
| 运行日志归属清单、启动恢复与清退 | [运行日志归属与轮转](../design/observability.md#运行日志归属与轮转) | `tests/run_log_ownership.rs`（55 个）；`src/manifest.rs`、`src/runlog.rs` 单元 | I、U | Linux 已覆盖，Windows 已验证清单与 CLI 轮转 |
| 保留数量与清退批量（含中途失败） | [保留数量](../design/observability.md#保留数量) | `src/runlog.rs` 清退单元 4 个（注入删除失败的 seam）；`tests/run_log_ownership.rs` 大幅下调与中间替换用例 | U、I | 已覆盖（Linux）；Linux 已向 fsync、unlink 注入 EIO |
| 清单读取的资源约束与结构约束 | [清单格式](../design/observability.md#运行日志归属与轮转) | `tests/run_log_ownership.rs` 超大非 JSON、20000 条登记、深层嵌套用例 | I | 已覆盖（Linux） |
| 历史路径与轮转日志重名 | [运行文件写入与硬链接](../design/observability.md#运行文件写入与硬链接) | `tests/review_regressions.rs` 场景 15 用例 | I | 已覆盖（Linux） |

## 对照场景与修复回归

> 每个场景的输入与观察断言在所列正式测试中实现（沙箱内运行，不触碰真实用户目录）。“修复前”为修复台账记录的基线源码实际结果；“未单独运行”表示修复前未用该用例验证。

### 对照场景 01–20 映射

| 编号 | 场景 | 正式测试 | 修复前 | 当前 |
| --- | --- | --- | --- | --- |
| 01 | 正常过期 Cargo 产物 | `cli_dry_run::dry_run_lists_expired_candidates_and_changes_nothing` | 通过（基线） | 通过 |
| 02 | 硬链接另一名称位于候选外 | `review_regressions::s02_hard_link_outside_candidate_contributes_zero_bytes` | 通过（正向） | 通过 |
| 03 | 两个硬链接均位于候选内 | `cli_dry_run::hard_link_inside_candidate_is_counted_once` | 通过（基线） | 通过 |
| 04 | 候选内部深层 .noclean | `review_regressions::s04_deep_noclean_marker_protects_whole_candidate` | 通过（正向） | 通过 |
| 05 | 自定义标记启用后默认 .noclean 仍有效 | `review_regressions::r03_default_noclean_still_protects_when_custom_marker_is_set` | 失败 | 通过 |
| 06 | 自定义规则直接命中 .git | `review_regressions::r02_vcs_metadata_directories_are_never_candidates` | 失败 | 通过 |
| 07 | 排除子树内存在被占用的构建锁 | `review_regressions::s07_busy_lock_inside_excluded_subtree_is_not_probed` | 通过（正向） | 通过 |
| 08 | 不规范 Cargo 输出布局 | `review_regressions::s08_non_standard_cargo_layout_is_not_licensed` | 通过（正向） | 通过 |
| 09 | Cargo 交叉编译目标布局 | `review_regressions::s09_cross_target_layout_is_licensed` | 通过（正向） | 通过 |
| 10 | Cargo 与 Maven 共用 target | `review_regressions::s10_cargo_and_maven_sharing_target_keep_closed_license` | 通过（正向） | 通过 |
| 11 | Cargo 取证目录为符号链接 | `review_regressions::r04_cargo_evidence_through_symlinked_profile_is_refused` | 失败 | 通过 |
| 12 | 构建锁本身为符号链接 | `review_regressions::r05_build_lock_symlink_is_a_local_failure_not_a_free_lock` | 失败 | 通过 |
| 13 | 候选目录同时为另一个扫描根 | `review_regressions::r06a_scan_root_that_is_also_a_candidate_is_protected_in_both_orders` | 失败 | 通过 |
| 14 | 扫描根通过祖先链接绕过排除 | `review_regressions::r06b_excluded_project_reached_through_ancestor_alias_stays_excluded` | 失败 | 通过 |
| 15 | 历史文件与轮转日志直接重名 | `review_regressions::r01_history_named_like_rotated_log_is_refused_and_untouched` | 新增，修复前未运行 | 通过 |
| 16 | 配置文件与轮转日志重名 | `review_regressions::r01_config_named_like_rotated_log_is_never_renamed` | 失败 | 通过 |
| 17 | 轮转位置存在用户无关文件 | `review_regressions::r01_unrelated_file_named_dustoff_log_1_is_kept` | 失败 | 通过 |
| 18 | 超出保留编号的无关日志文件 | `review_regressions::r01_out_of_retention_user_file_is_never_deleted` | 失败 | 通过 |
| 19 | 轮转目标具有多个硬链接 | `review_regressions::r01_rotation_target_with_second_hard_link_keeps_both_names` | 通过（正向） | 通过 |
| 20 | 历史文件通过路径别名与轮转日志重叠 | `review_regressions::r01_history_alias_to_rotated_log_is_never_modified` | 失败 | 通过 |

### 修复条目与回归测试

本轮有三处旧期望随设计返工而改变：两个旧 R01 回归用例的退出码由 0 改为 1（运行文件用途冲突在副作用前拒绝，文件字节断言不变）；`r06b_home_reached_through_alias_is_refused` 由退出码 1 与“主目录”消息改为退出码 2 与“符号链接”原因（准入不再为核验等价性而跟随链接，经别名到达的根由发现阶段隔离，主目录不被扫描）；`l03_refused_alias_root_does_not_block_an_independent_control_root` 被 `l03_unverifiable_alias_root_stops_every_candidate_conservatively` 取代（位置无法核实的根使全部候选停止，不存在的根仍不影响其他根）。

| 修复编号 | 回归测试与单元测试 | 修复前 | 当前 |
| --- | --- | --- | --- |
| R01 轮转误删、覆盖或改写运行文件 | `review_regressions` 的 `r01_*` 七个用例（场景 15–20）；`tests/run_log_ownership.rs` 30 个归属清单用例；`src/manifest.rs`、`src/runlog.rs` 单元 | 失败 4，正向通过 2，新增 1 | 通过（方案 B，ADR-SAFE-048） |
| R02 `.git`、`.hg`、`.svn` 成为候选 | `r02_vcs_metadata_directories_are_never_candidates` | 失败 | 通过 |
| R03 自定义标记替换默认 `.noclean` | `r03_*` 三个用例 | 失败 1，通过 2 | 通过 |
| R04 Cargo 取证经符号链接或受保护路径 | `r04_*` 两个用例；`src/license.rs` 不安全证据单元 | 失败 1，通过 1 | 通过 |
| R05 构建锁为目录或符号链接；锁检查晚于保护 | `r05_*` 两个用例；`src/lock.rs` 链接拒绝单元；真实 cargo 持锁用例 | 失败 2 | 通过 |
| R06a 扫描根同时为候选 | `r06a_*` | 失败 | 通过 |
| R06b 祖先链接绕过排除；主目录别名 | `r06b_*` 三个用例 | 失败 2，通过 1 | 通过 |
| R06c 自定义挂载点候选（`unshare -Urm` 绑定挂载） | `r06c_*` 两个用例；嵌套根正向 | 失败 1，通过 1 | 通过 |
| R07 Windows 身份、链接数与重解析点 | 平台单元及原生集成 | 见原生复核 | 普通根与 Junction 通过，其他能力见缺口清单 |
| R08 日志上限溢出导致崩溃 | `r08_log_size_overflow_is_a_config_error_not_a_panic` | 失败（panic） | 通过 |
| R09 硬链接长度不一致与字节和溢出 | `src/evaluate.rs` 的 `length_change_across_candidates_is_rejected`、`byte_sum_overflow_is_rejected_instead_of_wrapping` | 未单独运行 | 通过 |
| R10 控制字符伪造报告行；错误被吞没 | `r10_control_characters_in_paths_cannot_forge_report_rows`；`control_characters_are_escaped_visibly`；`unverifiable_home_identity_refuses_scan_root_admission` | 失败（r10）；E2E 未单独运行 | 通过 |
| L-02 运行文件别名、缺失路径与未来轮转编号冲突 | `review_round2` 的 `l02_*` 六个用例；`review_regressions` 的两个 `r01_*` 用例由退出码 0 改为 1（冲突拒绝），文件断言不变 | 失败 7（`l02_*` 5、`r01_*` 2），对照通过 1 | 通过 |
| L-03 扫描根祖先别名绕过排除、标记与独立根保护（复审返工：由外向内、不先读根元数据、准入不跟随链接、位置无法核实则保守停止候选） | `review_round2` 的 `l03_*` 十一个用例，含三个权限屏障用例（链接祖先、被排除祖先、外层标记，两种根顺序）；`r06b_home_reached_through_alias_is_refused` 期望由退出码 1 改为 2（见下） | 屏障用例对“先读根元数据”的变异全部失败；首轮 4 失败 | 通过 |
| L-04 Cargo 取证先读取排除子树内部；有效证据与异常并存的语义 | `review_round2` 的 `l04_*` 四个用例；`license.rs` 七个单元（受保护分支、名称前后两种顺序下与有效证据并存、链接与权限错误不被掩盖、守卫故障、基目录受保护） | 首轮失败 2；“任一有效证据优先”被推翻 | 通过：全部输出目录都核验，不提前返回 |
| L-08 历史文件末端链接指向已登记轮转日志，清退删除其目标 | `run_log_ownership` 的 `l08_*` 四个；`runlog` 单元 `registered_objects_sharing_*`；`config` 单元 `config_leaf_link_*`、`windows_names_*` | 独立脚本 leaf：退出 0，`.1` 被删，历史链接悬空；`l08_*` 三个失败 | 通过：退出 1，对象与链接不变；持锁层与锁前层各有独立变异验证 |
| L-09 A/B 绑定挂载下独立扫描根的候选与内部目录 | `bind_mount_roots` 六个（含四个对照） | 独立脚本 same/nested：候选 1，6 B；两个用例失败 | 通过：same 候选 0；nested 选择性清理，0 B |
| L-09 C 绑定挂载来源位于受保护祖先之下（A′：mountinfo 辅助别名保护） | `bind_mount_roots` 新增 8 个；`mounts` 单元 12 个（合成输入）；`discovery` 单元 6 个（进程内合成快照 + 真实临时目录） | 独立脚本 marked、excluded_parent：候选 1，6 B；对应用例在禁用别名保护后失败（6 个集成用例 + 4 个单元） | 通过：marked、excluded_parent 候选 0；其余五个场景不变。mountinfo 不可读的端到端用例未执行 |
| L-10 运行中失去归属头仍追加 | `runlog` 单元 `append_stops_*`、`append_verification_*` | 独立脚本 live：文件增长至 106699 字节，退出 0 无告警；单元失败 | 通过：保持 9 字节，粘性故障，告警 |
| L-11 准入先探测内层再查外层标记 | `access_trace` 六个（`strace` 系统调用轨迹） | 轨迹先访问 proj、target、debug、deps；两个用例失败 | 通过：只查询外层标记；准入与发现共用入口核验 |
| L-12 pending 恢复先移除活动名后核验封存属性 | `run_log_ownership` 的 `l12_*` 四个 | 独立脚本 pending：活动名被移除；三个用例失败 | 通过：不移除、不提交，保留现场 |
| L-13 运行期间清单被替换，下一次轮转覆盖新文件 | `run_log_ownership` 的 `l13_*` 三个（端到端）；`manifest` 单元 11 个；`runlog` 单元 6 个（含轮转后新对象的追加前核验） | 独立脚本 live：退出 0，stderr 空，`.1` 已生成，新文件被 409 字节清单替换（两次复现一致；基线重现 `.1` 存在、清单 408 字节） | 通过：他人的文件 9 字节原样保留，无 `.1`，stderr 告警；对照场景正常轮转 |
| L-14 仅改变扫描起点，受保护目录重新成为可清理候选 | `bind_mount_roots` 新增 8 个（含轨迹）；`shield` 单元 7 个；`mounts` 单元 `related_*` 4 个 | 独立脚本 exclude、marked、marked-reverse、deep、subdir：候选 1，6 B；direct 0，control 6 B | 通过：前五者候选 0，0 B；direct 0；control 6 B |
| L-15 全局挂载快照失效被报告为局部失败 | `runner` 单元 7 个（经 `scan_round` 的真实编排、发现、评估与报告渲染，合成快照） | 退出码 2，报告“未发现候选” | 通过：退出码 1，标准输出为空，“本轮未执行扫描”；单根不一致 2；策略剪枝 0；整体优先 |
| L-16 截断到文件系统类型的挂载记录仍通过解析 | `mounts` 单元 `truncated_and_incomplete_records_*`（12 种）、`complete_records_with_*`、真实快照用例 | 断言 `parse(b"1 0 8:1 / / rw - ext4").is_err()` 失败 | 通过
| L-17 同一对象经多个入口获得不同类别的保护时，结果取决于入口目录名 | `bind_mount_roots` 新增 4 个（脚本六场景×两种根顺序、兄弟并存、不同深度重叠、访问轨迹）；`shield` 单元新增 6 个（合并性质、顺序无关、显式排除与派生证据、嵌套、提前停止的入口核验） | 独立脚本：exclude-first 与 exclude-first-reversed 选择性清理 6 B（错误），marker-first 系两项整候选跳过；4 个集成用例失败 | 通过：六场景均与预期一致（marker 与四个混合场景跳过、0 B；exclude 选择性清理 6 B），不随入口名称、挂载顺序、根顺序变化 |
| L-18 挂载快照整体故障在标准错误中重复输出 | `runner` 单元 `an_unreadable_snapshot_*`、`an_unparseable_snapshot_*`、`healthy_scans_*`（真实订阅者构造函数，终端写入端替换为内存缓冲）；`scan_round` 上的 lint 禁止直接打印；隔离副本注入合成故障的真实进程验证 | 终端两条相同的错误（独立审查验证） | 通过：终端恰好一条（默认与 `--verbose`、日志可用与不可用均如此），日志恰好一条，标准输出为空，退出码 1 |
| A-01 配置快照混入运行期保护状态，发现与评估依赖隐式准备顺序，保护模块与发现模块双向引用 | `shield` 单元 `two_rounds_*`、`without_a_mount_snapshot_*`、`an_unreadable_exclusion_boundary_*`；既有全部 304 项作为行为保持证据 | 评估调用发现的保护判断；`Snapshot` 有三个需分步赋值的字段 | 通过：`Snapshot` 不可变；只能经 `Admitted::admit` 与 `Admitted::prepare` 得到 `Guard`；发现与评估共用同一 `Guard`；挂载关系每根只推导一次 |
| L-19 非 Linux 的挂载快照占位值（0）被公共发现逻辑当作真实观察，Windows 普通扫描根被判为挂载信息不一致 | `discovery` 单元 2 个（Linux 无别名挂载 ID 不一致；无快照平台的普通根，经发现与评估）；`mounts` 单元 2 个（Linux 快照总带挂载 ID；不适用与 `Some(0)` 区分）；`runner` 单元 1 个（Linux 无别名不一致，退出码 2，另一根保留）；Windows 原生条件用例 `an_ordinary_scan_root_is_entered_*` 与 `mounts` 非 Linux 单元 2 个（原生已执行） | 独立副本（切换非 Linux 的 `MountView`，保留真实非零观察）：普通版退出 0、候选 1、6 B；对照版退出 2、候选 0、0 B，“快照 0，实际 15852” | 通过：隔离副本同一对照版，退出 0、候选 1、6 B；四个变异（占位值参与比较、核验永不失败、Linux 快照不带 ID、无别名时跳过核验）均被测试捕获 |
| 第七轮收尾 S-01：`mounts::related` 删除不可命中的结果去重（挂载 ID 在解析时已唯一，每个挂载每轮至多一条关系） | 既有用例不变：`mounts` 单元 `complete_records_with_any_number_*`（同一来源的五个挂载，不同 ID 的相同覆盖范围各自保留）、`related_lists_multiple_entries_*`、`nested_binds_and_*`、重复 ID 解析拒绝；`bind_mount_roots` 多入口与两种挂载顺序；`shield` 合并顺序无关用例 | 等价简化，行为不变 | 通过：全部既有用例，期望不变 |
| 第七轮收尾 S-02：`discovery::alias_protection` 直接迭代别名（`peekable`），去掉临时集合；`confirm_mount` 仍在空判断之前 | 既有用例不变：`a_linux_root_without_aliases_*`、`a_platform_without_a_mount_snapshot_*`、`an_alias_that_*`、`a_protected_alias_*`、`bind_mount_roots` 多入口故障 | 等价简化，行为不变 | 通过：全部既有用例，期望不变 |
| 第七轮收尾 L-20：Windows 回归测试的注释高估断言范围；树快照不含文件内容 | `windows_reparse` 的 `an_ordinary_scan_root_*` 注释改为实际范围，树快照增加目录项集合与普通文件字节（不跟随链接）；`mounts` 非 Linux 单元注释同步；不断言卷序列号非零 | 注释称原生单测已断言非零卷序列号，实际并无此断言；快照只含名称、长度、时间、只读位 | 原生普通根测试通过 |
| 排除身份读取失败被当作排除（同根因） | `review_round2` 的 `exclusion_identity_read_failure_*` | 退出 0，“故障 0 个”，被报告为正常剪枝 | 通过：局部故障，退出 2 |
| L-01 活动日志身份复用接管同名用户文件 | `review_round2::l01_reused_identity_of_a_user_active_file_is_not_adopted`（合法版本 2 清单，身份相同、无归属头）；`run_log_ownership` 的 10 个 `l01_*`（生命周期、令牌不同、头损坏八类、替换、身份不符、硬链接、pending、封存清退、版本 1 保留、创建中断四类）；`src/ownership.rs`、`src/manifest.rs`、`src/runlog.rs` 单元（随机源失败、大小含归属头） | 失败（复现用例追加进用户文件）；令牌用例随格式新增，对三处令牌比较做了删除变异，各有用例失败 | 通过（方案 A，ADR-SAFE-048 修订） |

### P0–P3 验证缺口补测

| 补测项 | 用例 | 结果 |
| --- | --- | --- |
| 默认配置路径 | `default_config_location_is_used_when_dash_c_is_absent`；`relative_xdg_config_home_is_rejected_without_fallback` | 已覆盖（Linux） |
| 真实 Cargo 持锁互操作 | `real_cargo_build_holding_its_lock_is_reported_busy` 和 `real_cargo_build_blocks_the_candidate_until_release` | 已覆盖（Linux、Windows） |
| 日志打开失败与清单故障 | `dry_run_continues_when_active_log_cannot_be_opened`；`tests/run_log_ownership.rs`（清单写入占用、活动路径变目录） | 已覆盖；Linux 已注入同步、写入和清退错误 |
| 绑定挂载与候选边界 | `r06c_custom_mount_point_candidate_is_a_mount_boundary`、`tests/verification_gaps.rs`（`unshare -Urm`，普通目录对照） | 候选级与发现阶段跨挂载剪枝已覆盖；`a_manifest_copied_*` 在私有 tmpfs 上验证拒绝接管 |
| kondo-lib 23 类映射与许可矩阵 | `project.rs` 精确标记与后缀单元（与上游源码逐项一致）；`license.rs` 矩阵单元 | 锁定版本逐类预演已覆盖，升级需重新核查 |
| Node 两种映射分支 | `tests/verification_gaps.rs`（React Native 额外路径与 Angular 缓存）；`license.rs` 证据单元；`s08`–`s10` | 两个分支已覆盖；额外文件访问与上游版本变化未单独核实 |
| Windows 原生 | 单元、普通根、Junction、双卷、长路径、共享冲突和真实构建 | 双版本连续回归通过，详见 Windows 原生复核 |


## 覆盖缺口

未覆盖项与原因如实记录。缺口未关闭前，相关能力不得在任何文档中标记为通过。

### 缺口清单

| 缺口 | 原因 | 影响与处理 |
| --- | --- | --- |
| Windows 预演 | 长路径、共享冲突和真实 Cargo 已实测 | 仅默认构建布局，不保证探测后不会启动构建 |
| 跨设备检测 | 私有命名空间中通过绑定挂载剪枝和 tmpfs 日志复制测试 | 未覆盖所有文件系统组合 |
| 别名保护的平台覆盖（L-09 C、L-14）：只覆盖本进程挂载命名空间可见的挂载；“mountinfo 不可读”只用进程内合成快照验证（`runner` 单元经真实编排与报告渲染，不是真实 procfs 故障），真实命名空间中覆盖 `/proc/self/mountinfo` 的端到端用例未执行；btrfs 子卷与独立设备只有合成 mountinfo 单元；被遮蔽的来源没有可证明的保护（能力边界，有用例固定）；Windows 无对应机制 | 在本环境把合成文件绑定到 `/proc/self/mountinfo` 的操作被自动权限审查拒绝，未重试；未找到别名不代表不存在别名 | 不标记为平台已验证。需维护者在可控环境补跑真实不可读场景 |
| “受保护对象内部有会导致访问失败的对象”（L-14） | `unshare -Urm` 的命名空间 root 对映射到自己的文件拥有 CAP_DAC_OVERRIDE，权限屏障（mode 000）在该环境内无效，无法用权限错误证明“未进入” | 改以 `strace` 访问轨迹证明受保护对象内没有任何访问（陷阱目录）；未做权限屏障版本 |
| Windows 卷与日志 | 两个 NTFS 卷及跨卷 Junction 已实测，清单替换与轮转通过 | 未验证卷挂载点或断电持久性 |
| 非 Linux 平台“能力不可用按成功处理”的既有位置（专项核查登记）：目录同步在非 Unix 为空实现；非 Linux 的 `MountView::load` 成功且不提供别名保护 | 前者是已记录的 Windows 残留（见清单对象连续性行）；后者由 L-19 的 `None` 类型表达，Windows 的保护由对象身份与重解析点检查承担 | 已知残留，Windows 原生运行前不得记为通过 |
| L-18 的终端输出验证：生产路径的终端层经 `runlog::subscriber` 在进程内验证；真实进程的验证在隔离的临时源码副本中注入合成挂载快照故障完成（默认、`--verbose`、日志不可用三种），不是仓库内的常驻用例，也不是真实 procfs 故障 | 常驻用例无法在不覆盖 `/proc/self/mountinfo`（此前被拒绝，不重试）的前提下对真实二进制注入该故障 | 以 `scan_round` 上禁止直接打印的 lint 防止回归；真实 procfs 故障未验证 |
| 清单连续性（L-13） | 最后核验到重命名的窗口及同长度同修改时间改写仍存在。Windows 方案 A 回归未复现错误 5 | 保留 ADR-SAFE-051 信任边界，核实替换失败处理。非 Unix 目录同步仍为空实现 |
| 访问轨迹测试依赖 `strace` 与允许跟踪子进程的环境；权限屏障测试须非 root | 缺 `strace` 时用例失败而不是跳过 | 环境前提，写入工程文档 |
| 日志故障注入的范围 | Linux 真实子进程的同步、追加、清退失败已覆盖 | 未模拟断电或 Windows 对应系统调用失败 |
| 清单资源的已知工程限制：流式解析非恒定内存，合法记录集合须完整驻留，写回另有缓冲，异常超长字符串与大量合法记录仍消耗相应资源 | 维护者裁决不设固定字节数或业务上限，不新增公开配置、第三方依赖或存储机制；这不表示异常输入的资源问题已解决 | 已知工程限制保留。重审条件：实际规模数据、资源事故或独立审查证据（见 [运行日志归属与轮转](../design/observability.md#运行日志归属与轮转)） |
| 存量用例的输出字符串断言 | 已审查 11 个仅断言退出码与输出的用例：未接通命令用例已补状态断言；其余以候选行缺失、退出码或报告文本体现业务结果，无副作用声明，记为已审查 | 新增用例断言文件状态与退出码 |
| R01 运行日志保留与所有权 | 已按 ADR-SAFE-048 实现并通过测试，归属令牌（版本 2）取代“仅凭身份”的认领。残留：归属头可被能读取日志的本地用户复制（遵守可信本地文件系统边界，不防御同权限恶意用户）；Windows 清单发布、轮转与令牌生成已原生运行，目录同步仍为空实现；其他 Unix 平台无已核验的随机源，会降级 | 保留平台限制 |
| Windows 重解析点 | 三个 Junction 用例原生通过。未知 tag 仅判定表覆盖 | 未知重解析点端到端行为待验证 |
| 位置无法核实的扫描根保守停止全部候选 | `l03_unverifiable_alias_root_*` 与不存在根的对照已测；该保守范围比“只停止受影响候选”更宽，因为链接根的真实位置在不跟随链接的前提下无法证明 | 如维护者希望缩小范围，须另行裁决 |
| 排除路径身份解析 | `resolve_exclusion_identities` 只读取配置中排除路径自身的元数据，并跟随链接以扩大排除范围；不读取排除目录内容 | 作为已知取舍记录；不属于扫描根的核验链 |
| 真实清理与历史追加的衔接 | P5 已在 Linux 与 Windows 沙箱接通并覆盖三锁、开始/结果日志故障、审计缺口停止与实际字节计量 | 断电持久性与 Windows `SetFileInformationByHandle` `EIO` 故障注入未实测 |
| 真实删除、删除结果未知、受限只读重试 | P5 已实现并通过双平台沙箱全量回归与独立准出复核；Linux 注入 `unlinkat` `EIO` 覆盖 `unknown` | 未知标签重解析点端到端与非 `EIO` 内核级故障未覆盖 |
| daemon 调度、配置重载、信号退出 | P6 已在 Linux（含 `SIGTERM`/`SIGINT` 与 `SigCgt` 不捕获 `SIGHUP`）及 Windows（首轮、锁释放、配置重载与 `SetConsoleCtrlHandler` 注册卸载）实测通过；交互式 Win32 控制台按键 `Ctrl+C` 未经独立交互会话下发 | 保留记录为 Windows 交互控制台现场触发未实测，其余调度与重载能力均已验证 |

## 依赖资格现状

依赖选择与版本以 [工程基线](../engineering/build-and-release.md) 为准。本表记录实测的版本与核验结论。

### 依赖版本与核验

| 依赖 | 版本 | 许可证 | 声明 MSRV | 用途与核验 |
| --- | --- | --- | --- | --- |
| kondo-lib | 0.9.0（精确约束 `=0.9.0`） | MIT | 未声明（经 1.90.0 构建通过） | 只使用 `ProjectType`、`Project` 与 `artifact_dirs()`；未调用上游扫描、测量与清理。传递依赖含 walkdir，符合“不排斥上游传递依赖”的约束 |
| clap | 4.6.10（derive） | MIT OR Apache-2.0 | 1.85 | 命令行解析 |
| humantime | 2.4.0 | MIT OR Apache-2.0 | 1.60 | 时长解析与 RFC3339 时间戳 |
| serde | 1.0.230（derive） | MIT OR Apache-2.0 | 1.71 | 配置反序列化 |
| serde_json | 1.0.157 | MIT OR Apache-2.0 | 1.71 | 锁文件证据的 JSON 解析 |
| toml | 1.2.3 | MIT OR Apache-2.0 | 1.85 | 配置 TOML 解析 |
| thiserror | 2.0.21 | MIT OR Apache-2.0 | 1.77 | 可判别错误类型 |
| tracing | 0.1.45 | MIT | 1.71.0 | 事件分级 |
| tracing-subscriber | 0.3.24 | MIT | 1.71.0 | 文件层与标准错误层的格式化 |
| rustix | 1.1.6（仅 Linux，`fs`、`rand` 特性） | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | 1.65 | `statx` 挂载 ID、`O_NOFOLLOW`、`getrandom`（归属令牌） |
| signal-hook | 0.3.18（仅 Linux，无默认特性） | Apache-2.0/MIT | 1.90.0 实测通过 | 仅 `flag::register` 注册 `SIGINT` 与 `SIGTERM` 设置退出标志；不引入 `cc`/`channel`/`iterator` |
| tempfile | 3.27.0（dev） | MIT OR Apache-2.0 | 1.63 | 测试沙箱 |
| windows-sys | 0.101.0（仅 Windows 目标） | MIT OR Apache-2.0 | 1.85 | 句柄身份、链接数与 reparse 标签的只读查询、清单首次发布 `MoveFileExW`、P5 受限删除恢复、P6 `SetConsoleCtrlHandler`；启用 Win32_Foundation、Win32_Security_Cryptography（仅 `BCryptGenRandom`）、Win32_Storage_FileSystem、Win32_System_Console、Win32_System_SystemServices；`unsafe` 仅位于平台与信号模块的 FFI 段 |

Windows 只读观察依赖 windows-sys 已按维护者批准加入，详见 [Windows 只读观察依赖与交叉检查](../engineering/build-and-release.md#windows-只读观察依赖与交叉检查)。
