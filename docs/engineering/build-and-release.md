# Rust 工具链与平台依赖

## 验证与资格

按维护者授权确认 D04。以下入口已由 P0 建立，实测结果见 [测试追踪](../testing/traceability.md)。验证目标见[需求与验证层次](../design/verification.md#需求与验证层次)，替身限制见[项目编码约束](coding-constraints.md#故障注入与重审)。

- 获准初始化后，先核对官方版本来源、许可证、维护状态和最低工具链要求。在两平台以最低版和日常稳定版核对锁定依赖图并做最小真实构建。发现适配按[内置分级](../design/verification.md#内置产物分级)逐类核对上游访问、错误传播及映射，不因构建成功扩大许可。
- 默认拟用 `cargo test` 覆盖纯逻辑、临时资源组件、常规集成与少量 CLI 流程。环境变量、当前目录在隔离子进程中设置，锁场景与无关进程派生隔离，用明确的就绪与释放信号协调，禁止靠固定睡眠推测时序。
- 需特殊权限、挂载或外部 Cargo 环境的验证在对应原生平台单独运行，入口待构建配置建立后确定。缺少环境记为未验证。启用相关能力前实测[平台与锁互操作](../design/verification.md#平台与锁互操作)、路径和挂载约束、Windows 重解析点与只读重试、配置与运行文件写入安全、删除结果确认与审计故障。资格失败只重审受影响边界，禁止降低安全要求。

## 工具链基线

遵守[项目基线绑定](coding-constraints.md#工程基线适用范围)。获准初始化并生成锁文件后，在 Linux、Windows 的最低支持版和日常稳定版上分别核对依赖图并执行下列拟定检查。格式和 lint 在日常稳定版执行，平台专属验收另行标明环境和入口。以下命令已在当前构建配置上执行，实测结果见 [测试追踪](../testing/traceability.md#检查执行结果)。

| 检查 | 入口 |
| --- | --- |
| 依赖图与构建 | `cargo tree --locked`、`cargo build --locked` |
| 格式与 lint | `cargo fmt --all --check`、`cargo clippy --locked --all-targets -- -D warnings` |
| 默认测试与发布构建 | `cargo test --locked`、`cargo build --release --locked` |

维护者确认 Rust Edition 2024，最低支持 Rust 1.90.0，日常开发采用稳定版，不依赖 nightly 专属能力。Linux 和 Windows 各交付单一可执行文件。锁定依赖时必须在最低版本和日常稳定版上核对两个平台的完整依赖图与构建结果，单个库声明的最低版本不能代替验证。见 [ADR-ENG-003](../adr/topics/engineering.md#adr-eng-003)。

## 平台与文件锁

| 场景 | 已确认的工程边界 |
| --- | --- |
| 通用文件访问 | 优先标准库，平台专属操作集中在[平台访问职责](../design/architecture.md#运行模型)内，限制不安全代码的可见范围 |
| Linux | 仅在该目标直接引入 rustix，按需启用目录描述符、受限路径解析等能力。运行时读取 `/proc/self/mountinfo`（标准库，单次运行一次），缺少 procfs、不可读或无法解析时是整体失败（退出码 1，本轮不执行扫描），见[绑定挂载别名保护](../design/discovery.md#别名保护的失败范围) |
| Windows | 仅在该目标直接引入 windows-sys，按需启用句柄、属性、身份和文件操作所需模块。没有 Linux 的挂载快照：挂载 ID 核验不适用（不是占位值），由对象身份、卷序列号与重解析点检查承担，见[挂载快照的平台适用性](../design/discovery.md#挂载快照的平台适用性) |
| 单实例锁、[日志目录锁](../design/architecture.md#日志目录互斥)、[历史文件锁](../design/architecture.md#历史文件互斥)与构建锁 | 使用标准库 `std::fs::File`，轮次锁与构建锁采用非阻塞排他锁，历史查询采用非阻塞共享锁 [try_lock_shared](https://doc.rust-lang.org/std/fs/struct.File.html#method.try_lock_shared)（自 Rust 1.89 稳定），区分竞争与其他 I/O 错误，不直接依赖 fs4。前两把锁使用专用锁文件，真实轮次直接锁定历史文件，须验证同一持锁句柄可读取尾行并追加且不截断，构建锁只探测现有对象，不得为了获得锁修改产物权限 |

见 [ADR-ENG-001](../adr/topics/engineering.md#adr-eng-001) 和 [ADR-ENG-002](../adr/topics/engineering.md#adr-eng-002)。研究版本未锁定。正式启用前须通过[平台和锁验收](../design/verification.md#平台与锁互操作)，并验证[可信本地环境下的身份与路径防护](../design/architecture.md#平台安全与依赖选型)。

## 项目发现依赖

- 以 [kondo-lib 0.9.0](https://docs.rs/kondo-lib/0.9.0/kondo_lib/) 为首个批准的适配基线。实施时精确约束该版本，禁止自动跟随兼容升级。仅在发现职责内使用 `ProjectType`、`Project` 和 `artifact_dirs()`，不调用上游扫描、测量或清理入口。升级前核对项目身份、映射差异、附加访问与错误传播，复审受影响的[内置许可](../design/discovery.md#内置产物许可与多级路径)，完成[发现验收](../design/verification.md#项目发现与剪枝)后再显式切换。
- Dustoff 用标准库与[平台访问能力](#平台与文件锁)控制遍历，在打开子目录前决定是否剪枝，保留枚举及元数据错误。不得直接依赖 walkdir。该限制不排斥上游的传递依赖。
- 只用标准库对单个原生目录名执行精确、固定前缀或固定后缀匹配，不引入 globset 或 glob。校验按[自定义规则授权](../design/discovery.md#自定义规则授权)执行。不得用有损字符串转换的结果建立身份或授予删除权限。

选型依据见 [ADR-ENG-004](../adr/topics/engineering.md#adr-eng-004)、[ADR-ENG-005](../adr/topics/engineering.md#adr-eng-005) 和 [ADR-ENG-006](../adr/topics/engineering.md#adr-eng-006)。

## CLI 与数据编解码

| 边界 | 已确认选型与职责 |
| --- | --- |
| 命令行 | clap 启用 derive，解析子命令、全局选项、参数冲突和帮助。路径保留原生表示，业务校验留在配置层 |
| 配置 | serde 启用 derive，toml 负责类型化反序列化。按[配置校验](../design/api-contract.md#配置校验)完成结构和业务检查后才能发布快照。init 使用带中文注释的静态模板，不直接引入 toml_edit |
| 历史 | serde_json 按行读写 JSONL，独立处理 history 的 JSON 输出。追加须满足[应用缓冲与写入确认要求](../design/observability.md#历史追加成功判据)，损坏恢复遵循[记录生命周期](../design/architecture.md#资源生命周期与恢复)，写入错误必须返回给编排 |
| 时长 | humantime 将约定的时长字符串转换为标准库 Duration。项目负责输入范围、安全下限及溢出校验。库可接受的其他语法不自动成为公开承诺 |
| 目录与展开 | 用标准库及已有平台能力解析[默认路径](../design/api-contract.md#配置路径与初始化)，不直接引入 humantime-serde、directories 或 shellexpand |

选型依据见 [ADR-ENG-007](../adr/topics/engineering.md#adr-eng-007)、[ADR-ENG-008](../adr/topics/engineering.md#adr-eng-008) 和 [ADR-ENG-009](../adr/topics/engineering.md#adr-eng-009)。本组选型不锁定调研版本。

## 信号、运行日志与错误处理

| 边界 | 已确认选型与职责 |
| --- | --- |
| daemon 退出 | Linux 用 signal-hook 的 flag 注册 SIGINT 和 SIGTERM。Windows 用已有 windows-sys 的 SetConsoleCtrlHandler 接收控制台 Ctrl+C。回调只设置退出请求，禁止执行清理、写日志或释放轮次资源。不得将控制台处理等同于原生服务停止通知 |
| 运行日志 | tracing 产生事件，tracing-subscriber 分级和格式化；缺省使用 Dustoff 标准库同步写入文件、按大小轮转，并按已证明归属的清单限制保留数量；预演可按 logging.output 选择 stdout 诊断输出。清单以 serde 与 serde_json 读写，按句柄核验后流式解析（非恒定内存，已知限制见同一页面的运行日志归属节），不设固定上限，格式见[运行日志归属与轮转](../design/observability.md#运行日志归属与轮转)，不直接引入 file-rotate。禁止把历史 JSONL 接到轮转器或用日志回调返回值推定审计成功 |
| 时间戳 | 复用 humantime 输出 RFC3339 UTC 时间戳。闲置判断使用原始时间精度，不解析展示字符串反推。无需直接引入 chrono |
| 错误 | thiserror 定义可判别错误，标准库 Result 传播，保留底层原因及操作上下文。入口转换退出状态，不直接依赖 anyhow |
| 测试 | tempfile 仅为开发依赖。使用 TempDir 隔离项目、链接目标、配置、锁、运行日志和历史，禁止访问真实用户目录 |

按授权裁定，先格式化完整运行日志事件并计算含换行的编码字节数。将超出单文件上限时先轮转，再整条写入。单条超限时保留级别与截断标志，在字符边界缩短正文。重启或恢复时按实际文件长度判断，已有文件超限也不得截断原文。保留数量不含活动文件。仅管理已确认属于 Dustoff 的日志文件，配置与历史不得落入轮转文件集合。

记录模块直接向编排返回必要事件的同步写入结果。禁止仅凭 tracing 事件已发出、后台队列已接收或文件打开成功就放行删除。开始事件不得因控制台级别被过滤。检查现有长度、轮转、清退旧日志、重新打开、写完整事件和排空应用缓冲的错误均须可见。发生错误按[运行日志失效与恢复](../design/observability.md#运行日志失效与恢复)处理。轮转中断后须重新核验文件归属与实际状态，禁止为恢复而覆盖未知文件、追随链接或重放清理。

依据见 [ADR-ENG-010](../adr/topics/engineering.md#adr-eng-010)、[ADR-ENG-013](../adr/topics/engineering.md#adr-eng-013) 和 [ADR-ENG-012](../adr/topics/engineering.md#adr-eng-012)。本组未锁定具体版本，直接依赖限制不排除间接依赖。

## Windows 只读观察依赖与交叉检查

维护者批准的 `windows-sys` 用途包括：P3–P4 的身份、链接数与重解析点只读查询、`BCryptGenRandom` 归属令牌随机源与[清单首次发布](../design/observability.md#清单写入协议)（`MoveFileExW`，标志为 0）；2026-12-17 授权 P5 使用既有特性内的句柄级受限删除、单链接只读属性单次重试清除与安全恢复（`SetFileInformationByHandle`、`FileDispositionInfo`/`FileDispositionInfoEx`、`FileBasicInfo`、`CloseHandle`）；以及 2026-12-17 授权 P6 启用 `Win32_System_Console` 仅用于 `SetConsoleCtrlHandler` 退出标志。`windows-sys` 只在 Windows 目标下引入，Linux 构建图不含该依赖；Linux 信号退出按维护者批准引入 `signal-hook 0.3.18`（`default-features = false`）。`unsafe` 仅位于平台与信号模块的 FFI 段，每个调用紧邻 `SAFETY` 注释并由 `#[expect(unsafe_code)]` 标明范围。

### 依赖与特性

| 依赖 | 版本与约束 | 许可证 | 声明 MSRV | 启用特性 | 用途 |
| --- | --- | --- | --- | --- | --- |
| windows-sys | 0.101.0（Cargo.toml 声明，锁文件固定） | MIT OR Apache-2.0 | 1.85 | Win32_Foundation、Win32_Security_Cryptography、Win32_Storage_FileSystem、Win32_System_Console、Win32_System_SystemServices | 句柄身份（`GetFileInformationByHandle`）、链接数、reparse 标签（`GetFileInformationByHandleEx`）、清单首次发布 `MoveFileExW`、P5 受限句柄删除与单链接只读恢复（`SetFileInformationByHandle`、`CloseHandle`）、P6 `SetConsoleCtrlHandler` 退出标志；`Win32_Security_Cryptography` 仅用于 `BCryptGenRandom` |
| rustix（仅 Linux） | 1.1.6 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | 1.65 | fs、rand | `statx` 挂载 ID、`O_NOFOLLOW`、`openat2`/`unlinkat`/`RawDir`、`getrandom`（归属令牌随机数） |
| signal-hook（仅 Linux） | 0.3.18 | Apache-2.0/MIT | 1.90.0 实测通过 | 无默认特性（`default-features = false`） | 仅 `flag::register` 注册 `SIGINT` 与 `SIGTERM` 设置退出标志，避免接管 `SIGHUP` |

### 交叉检查命令

| 检查 | 命令 | 本轮结果 |
| --- | --- | --- |
| 交叉编译检查 | `cargo +1.94.0 check --locked --all-targets --target x86_64-pc-windows-gnu` | 通过 |
| 交叉 clippy | `cargo +1.94.0 clippy --locked --all-targets --target x86_64-pc-windows-gnu -- -D warnings` | 通过 |
| 交叉测试构建 | `cargo +1.94.0 test --locked --target x86_64-pc-windows-gnu --no-run` | 1.94.0 与 1.90.0 均通过，原生执行见下文 |

Windows 目标图中同时存在 windows-sys 0.61.2，由 tracing-subscriber（经 nu-ansi-term）、tempfile 与 winapi-util 传递引入，属上游依赖，并非本项目直接选型。

Windows 原生复核使用 MinGW 交叉构建，集成测试编译时将 CARGO_BIN_EXE_dustoff 指向同目录的 dustoff.exe。传输后核对 SHA-256，将工作目录、临时目录、用户环境指向 NTFS 沙箱，串行运行同版测试。`windows_reparse` 的真实构建用例要求 Windows 原生 Cargo、rustc 和链接器可用。将 `CARGO`、`RUSTC` 指向同版工具，将 `CARGO_HOME` 和构建输出隔离在沙箱中。共用夹具 `tests/common/cargo_build.rs` 运行无依赖的 `cargo build --offline`，通过就绪和释放文件同步。结果见[测试追踪](../testing/traceability.md#检查执行结果)。

日志与删除故障注入用例（`tests/run_log_ownership.rs`、`tests/p5_real_run.rs`）需要 Linux `strace` 支持 `-P` 路径过滤、`-yy` 文件描述符解码及 `inject` 系统调用故障注入（含 `unlinkat` 与 `write` EIO 注入）。跨设备与挂载边界用例另需 `unshare -Urm`、私有 tmpfs/`mount --bind`、`stat`、`cp` 和 `cmp`，不能挂载时不得记为通过。

访问顺序测试（`tests/access_trace.rs`）用 `strace -f -e trace=%file` 记录真实系统调用轨迹，要求 `strace` 可用且允许跟踪自己的子进程；缺失时用例失败而不是跳过。挂载测试（`tests/bind_mount_roots.rs`、`tests/verification_gaps.rs`）要求 `unshare -Urm` 可用，别名保护用例另需能在命名空间内 `mount --bind` 与 `mount -t tmpfs`。“mountinfo 不可读”的失败语义只用进程内合成快照验证；在真实命名空间中覆盖 `/proc/self/mountinfo` 的端到端用例未执行（见[验证](../design/verification.md#第三轮复审修复验收)的未验证项）。

访问边界类测试依赖权限屏障（mode 000 的目录）：须以非 root 用户运行，以 root 运行时这些用例会失败而不是静默通过。

交叉编译与静态检查通过不构成 Windows 行为验证。Windows 行为须在原生环境执行 `cargo test --locked` 或运行同版锁定依赖交叉构建的测试程序，或在具备 mingw-w64 与 wine 的环境执行交叉测试后方可记为通过。
