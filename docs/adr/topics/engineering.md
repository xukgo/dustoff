# 工程选型决策依据

## ADR-ENG-001

Active · 2026-12-16 · 维护者确认 Q25 B · [平台访问](../../engineering/build-and-release.md#平台与文件锁)

标准库单独使用不足以表达所需的平台路径与句柄控制。Linux 采用 rustix 以减少直接调用 libc 的不安全边界，Windows 采用 windows-sys 保留原生操作能力。接受两端独立适配和验证成本。

## ADR-ENG-002

Active · 2026-12-16 · 维护者确认 Q26 A · [文件锁](../../engineering/build-and-release.md#平台与文件锁)

同步非阻塞锁需求已有标准库入口。未选择直接引入 fs4 或自行维护两套锁封装。若平台互操作验证失败，重新评估，禁止将探测失败降级为未占用。

## ADR-ENG-003

Active · 2026-12-16 · 维护者确认 Q27 C · [工具链基线](../../engineering/build-and-release.md#工具链基线)

选择明确的最低稳定版本，避免仅跟随最新工具链时兼容范围漂移。放弃更早版本的兼容面，保留标准库锁能力。1.90 是项目选择，未主张它是锁接口的最低可用版本。

## ADR-ENG-004

Active · 2026-12-16 · 维护者确认 Q28 A · [项目发现依赖](../../engineering/build-and-release.md#项目发现依赖)

上游兼容升级也可能改变产物建议或额外访问行为。选择显式升级并重新审查，放弃自动跟随兼容版本的便利。

## ADR-ENG-005

Active · 2026-12-16 · 维护者确认 Q29 B · [项目发现依赖](../../engineering/build-and-release.md#项目发现依赖)

核查 [walkdir 2.5.0 的遍历和过滤顺序](https://docs.rs/walkdir/2.5.0/src/walkdir/lib.rs.html#851-909)发现过滤前可能已尝试打开子目录。直接使用该遍历器或仅在发现时使用都难以保证访问前剪枝。接受自行维护遍历逻辑的成本。

## ADR-ENG-006

Active · 2026-12-16 · 维护者确认 Q30 C · [项目发现依赖](../../engineering/build-and-release.md#项目发现依赖)

已确认的三种名称匹配形式无需通用 glob 语法。选用标准库以避免额外语法和转义规则扩大授权范围，未采用 globset 或 glob。

## ADR-ENG-007

Active · 2026-12-16 · 维护者确认 Q31 A · [CLI](../../engineering/build-and-release.md#cli-与数据编解码)

四个子命令共享全局选项。选择 clap derive，接受过程宏编译成本，避免 Builder 手动提取字段或自行维护参数错误和帮助文本。

## ADR-ENG-008

Active · 2026-12-16 · 维护者确认 Q32 A · [配置与历史](../../engineering/build-and-release.md#cli-与数据编解码)

采用 serde 配合 toml、serde_json 分别定义配置和历史模型。未选动态值逐字段提取，避免重复处理缺失字段和类型错误。配置失败不能静默撤销保护。

## ADR-ENG-009

Active · 2026-12-16 · 维护者确认 Q33 A · [时长与目录](../../engineering/build-and-release.md#cli-与数据编解码)

复用 humantime 避免自行维护时长转换。未采用完整适配库组合，目录布局已有明确约定，通用应用目录可能附加路径层级，展开范围也仅需当前用户主目录。

## ADR-ENG-010

Active · 2026-12-16 · 维护者确认 Q34 B · [信号处理](../../engineering/build-and-release.md#信号运行日志与错误处理)

采用 Linux 专用信号注册与已有 Windows 绑定。避免 ctrlc 的统一终止处理连带接管 SIGHUP，也避免自行维护两套原生注册实现。

## ADR-ENG-011

Superseded by [ADR-ENG-013](#adr-eng-013) · 2026-12-16 · 维护者确认 Q35 A · [运行日志](../../engineering/build-and-release.md#信号运行日志与错误处理)

选择 tracing、tracing-subscriber 与 file-rotate，接受比 log 门面更大的依赖面。未采用 log 搭配轮转库、log 搭配自研轮转或完全自研。轮转边界和失败可见性仍需独立验证。

## ADR-ENG-012

Active · 2026-12-16 · 维护者确认 Q36 A · [时间、错误与测试](../../engineering/build-and-release.md#信号运行日志与错误处理)

选择复用时长库格式化时间，保留类型化错误与临时沙箱。额外直接引入 chrono 和 anyhow 不能解决当前尚未覆盖的需求，故未采用完整组合。

## ADR-ENG-013

Active · 2026-12-16 · 维护者确认 Q56 A · [运行日志选型](../../engineering/build-and-release.md#信号运行日志与错误处理)

取代 [ADR-ENG-011](#adr-eng-011)。保留 tracing 与 tracing-subscriber，使用 Rust 标准库自行管理文件写入、大小轮转和保留数量。核查版本 file-rotate 0.8.0 的[打开失败说明](https://docs.rs/file-rotate/0.8.0/src/file_rotate/lib.rs.html#274-278)与[写入和刷新实现](https://docs.rs/file-rotate/0.8.0/src/file_rotate/lib.rs.html#579-603)显示，缺少文件句柄时可能丢弃事件却返回成功，无法直接满足[日志失效停止清理](safety.md#adr-safe-034)。维护补丁需要跟踪上游，另选轮转库仍需重新验证错误传播。接受自行验证双平台轮转与恢复的成本，以便编排直接取得写入结果。

## ADR-ENG-014

Active · 2026-12-17 · 第五轮复审维护者裁决（A-01、L-18） · [依赖方向](../../design/architecture.md#依赖方向)

配置快照曾携带三个需要在构造后分步填充的运行期字段（排除身份、扫描根身份、传递保护），发现要求调用方先赋值，空集合无法区分“尚未计算”与“确认没有保护”；评估还借发现模块调用保护判断与目录读取，保护模块与发现模块之间有双向引用。选择：配置快照保持不可变；新增的结构只有两个，且各自消除一类非法状态——`Admitted`（已准入、尚无挂载快照，不提供任何保护判断）与 `Guard`（本轮发现与评估共用的只读保护依据，只能由 `Admitted::prepare` 得到）。保护证据、入口核验、独立扫描根判断与配置准入集中在 `shield` 模块，依赖方向为 编排 → 保护 → 平台访问，发现与评估各自调用保护、互不调用；共用的目录项读取放入项目类型识别模块。挂载关系每个扫描根只推导一次，保护范围传递与入口别名核验复用它，推导失败的原因随该根保留，不再由调用方重算。终端诊断只经 `tracing` 订阅者输出一次，扫描编排函数的返回值只含标准输出文本与退出码，并以 lint 禁止其中的直接打印（L-18）。

未采用：全局字符串去重或消息缓存；为准备失败引入通用状态机或依赖注入；拆分为多个 crate；把准入与准备合并为一步（准入必须在取得锁与运行日志之前完成并保持“配置发布前拒绝”的既有契约，而挂载快照要在运行日志建立之后读取，以便故障写入日志）。
