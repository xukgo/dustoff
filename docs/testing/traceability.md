# 测试追踪与实测快照

> **Scope** 设计要求到测试入口的映射、当前源码的实测快照、覆盖缺口与依赖资格现状。
> **Not Covered** 验收预期本身见 [验收规格](../design/verification.md)；历史批次执行流水不保留，交 Git。
> **Source of Truth** 本页只记录当前源码与最近一次实测结果。测试层标记：U 单元，I 集成或端到端，R 原生平台。

## 实测快照

本节只替换为当前值。以下结果来自 P0–P3 实施工作区，基线提交为 `c81a6c6`，工作区含未提交改动，未执行提交或推送。

### 实测基线

| 项目 | 当前值 |
| --- | --- |
| 基线提交 | `c81a6c6`（工作区未提交） |
| 实施范围 | P0–P3，`run --dry-run` 完整流程 |
| 执行环境 | Ubuntu 24.04 系统，内核 5.15.0-198-generic，x86_64，远程 devspace 工作区 |
| 日常稳定版 | `rustc 1.94.0`（stable） |
| 最低支持版 | `rustc 1.90.0`（MSRV，`rust-version = "1.90.0"`） |
| 默认工具链 | nightly（仅作环境默认，未作为验收依据） |
| 交叉编译目标 | `x86_64-pc-windows-gnu`（只证明编译与静态检查，不代表 Windows 原生行为） |

### 检查执行结果

| 检查命令 | 平台与工具链 | 结果 |
| --- | --- | --- |
| `cargo fmt --all --check` | Linux，stable | 通过 |
| `cargo clippy --locked --all-targets -- -D warnings` | Linux，stable | 通过 |
| `cargo clippy --locked --all-targets --target x86_64-pc-windows-gnu -- -D warnings` | 交叉 Windows | 通过（仅静态检查） |
| `cargo test --locked` | Linux，stable | 通过：单元 37，集成 24，共 61 |
| `cargo +1.90.0 test --locked` | Linux，MSRV | 通过：单元 37，集成 24，共 61 |
| `cargo build --release --locked` | Linux，stable | 通过 |
| `cargo check --locked --all-targets --target x86_64-pc-windows-gnu` | 交叉 Windows | 通过 |
| `cargo tree --locked` | Linux | 105 行；依赖图中无 tokio |
| `node <handbook>/scripts/check-docs.mjs . --strict-warnings` | 文档 | 0 错误；1 告警（`docs/frd.md` 末尾空行，原始 FRD 受保护，不修改）；1 非阻断建议（`docs/design/verification.md` 超软预算） |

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
| 运行日志写入、截断与保留数量 | [运行文件写入与硬链接](../design/observability.md#运行文件写入与硬链接) | `src/runlog.rs` 单元 | U | 部分覆盖，见缺口 |
| 内置许可矩阵与类型映射 | [内置产物许可矩阵](../design/discovery.md#内置产物许可矩阵) | `src/license.rs`、`src/project.rs` 单元（23 类逐类映射） | U | 已覆盖；上游跨项目实测待补 |
| 产物身份证据（Cargo、Node、CMake） | [产物身份证据](../design/discovery.md#产物身份证据) | `src/license.rs` 单元；未许可用例 | U、I | 已覆盖 |
| 自定义规则语法与首条命中 | [自定义规则授权](../design/discovery.md#自定义规则授权) | `src/rules.rs` 单元；`tests/cli_dry_run.rs` 规则用例 | U、I | 已覆盖 |
| 仅通配命中不授权 Closed 内置 | [内置产物许可与多级路径](../design/discovery.md#内置产物许可与多级路径) | `tests/cli_dry_run.rs` 精确与通配用例 | I | 已覆盖 |
| 全局排除与豁免标记（项目根与候选内） | [扫描根与全局排除](../design/discovery.md#扫描根与全局排除)、[选择性清理与豁免标记](../design/cleanup-safety.md#选择性清理与豁免标记) | `tests/cli_dry_run.rs` 排除与标记用例 | I | 已覆盖 |
| 嵌套项目发现与扫描根顺序无关 | [嵌套项目与发现剪枝](../design/discovery.md#嵌套项目与发现剪枝) | `tests/cli_dry_run.rs` 嵌套与顺序用例 | I | 已覆盖 |
| 深层修改时间与候选级活跃度 | [活跃度与预演估算](../design/cleanup-safety.md#活跃度与预演估算) | `tests/cli_dry_run.rs` 深层新文件用例 | I | 已覆盖 |
| 阈值继承顺序（自定义、类型覆盖、全局） | [候选合并与阈值继承](../design/discovery.md#候选合并与阈值继承) | `src/evaluate.rs` 单元 | U | 已覆盖 |
| 符号链接与候选为链接不被跟随 | [需求边界](../design/requirements.md#产品范围与非目标) | `tests/cli_dry_run.rs` 符号链接用例（Linux） | I、R 待补 | 已覆盖（Linux） |
| 活跃构建锁探测 | [活跃构建锁](../design/cleanup-safety.md#活跃构建锁) | `tests/cli_dry_run.rs` 跨进程 `.cargo-lock` 用例 | I | 已覆盖（Linux）；真实 Cargo 待补 |
| 硬链接最后链接计量 | [硬链接与释放量](../design/cleanup-safety.md#硬链接与释放量) | `src/evaluate.rs` 单元；`tests/cli_dry_run.rs` 硬链接用例 | U、I | 已覆盖（Linux） |
| 选择性保留与运行文件保护 | [运行文件与清理范围重叠](../design/cleanup-safety.md#运行文件与清理范围重叠) | `tests/cli_dry_run.rs` 运行文件用例 | I | 已覆盖（Linux） |
| 审计路径可表示性 | [审计路径可表示性](../design/cleanup-safety.md#审计路径可表示性) | `tests/cli_dry_run.rs` 非 UTF-8 路径用例 | I | 已覆盖（Linux） |
| 预演不修改产物树，不创建历史 | [需求边界](../design/requirements.md#产品范围与非目标) | `tests/cli_dry_run.rs` 前后快照比较用例 | I | 已覆盖（Linux） |
| 未接通命令不误报成功 | [命令分流](../design/api-contract.md#命令分流与生命周期) | `tests/cli_dry_run.rs` 真实 run、daemon、history、init 用例 | I | 已覆盖 |

## 覆盖缺口

未覆盖项与原因如实记录。缺口未关闭前，相关能力不得在任何文档中标记为通过。

### 缺口清单

| 缺口 | 原因 | 影响与处理 |
| --- | --- | --- |
| Windows 原生行为：文件身份、重解析点与 Junction、只读属性、长路径、共享冲突、原生进程锁 | 当前无 Windows 原生运行环境；Windows 文件身份能力未实现 | 预演在 Windows 对所有候选按“身份无法核验”跳过，不会误判可删；端到端测试限定 Linux 编译运行。需原生 Windows 环境后补测 |
| 挂载边界实测：挂载 ID 不同的子目录、绑定挂载 | 沙箱无挂载权限，无法创建挂载 | 代码路径已实现但未实测。需具备挂载权限的 Linux 环境补测 |
| 真实 Cargo 持锁语义 | 当前以 `flock(1)` 模拟同类锁语义，未运行真实 `cargo` 构建 | 待补真实 Cargo 验证 |
| 运行日志故障注入：写入失败、轮转中断、重新打开失败、诊断输出 | 故障注入尚未建立，仅有逻辑路径与单元测试 | 属于 P1 准出条件，当前未满足，不得视为通过 |
| 发现适配逐类实测：上游映射变化、证据失效、跨项目冲突 | 仅有静态映射与证据的单元测试 | 属于 P2 准出条件，待补 |
| 历史追加、查询、尾行恢复 | P4 未授权实施 | 不适用于本轮 |
| 真实删除、删除结果未知、受限只读重试 | P5 未授权实施 | 不适用于本轮 |
| daemon 调度、配置重载、信号退出 | P6 未授权实施 | 不适用于本轮 |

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
| rustix | 1.1.6（仅 Linux，`fs` 特性） | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | 1.65 | `statx` 挂载 ID 与 `O_NOFOLLOW` |
| tempfile | 3.27.0（dev） | MIT OR Apache-2.0 | 1.63 | 测试沙箱 |

Windows 平台依赖 `windows-sys` 尚未加入，待实现 Windows 身份能力时再按资格流程引入。
