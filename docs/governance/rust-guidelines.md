---
baseline_source: ai-eng-handbook
baseline_version: v1.1.0
synced_at: 2026-12-16
---

# Rust 工程规范通用基线（v1.1.0）

> **文件定位**：跨项目通用的只读 Rust 工程基线，约束 Cargo workspace 与 crate 划分、可见性与公开 API、错误与 panic 边界、依赖与构建、测试组织和持续检查。业务项目可按需将本文件逐字锁定至 `<docs|doc>/governance/rust-guidelines.md`（顶部附 `baseline_source` / `baseline_version` / `synced_at` 版本锚点），或作为组织基线由项目文档引用。
>
> **职责分工**：本文件只维护跨项目通用的 Rust 工程规则；基于 tokio 的异步运行时、任务、取消与背压见 [rust-tokio-guidelines.md](rust-tokio-guidelines.md)；语言无关的状态责任、生命周期与能力边界见 [architecture-reference.md](architecture-reference.md)。各项目的 crate 映射、依赖方向、已批准例外与符合性差距维护在 `<docs|doc>/engineering/coding-guidelines.md` 或 `<docs|doc>/engineering/coding-constraints.md`，构建与检查命令维护在 `<docs|doc>/engineering/build-and-release.md`，实测验证证据维护在 `<docs|doc>/testing/traceability.md` 与 `<docs|doc>/state.md`。
>
> **适用原则**：根据项目的 Rust edition、MSRV、现有架构与已确认需求选用相关条目，不机械套用全部规则；项目的明确需求、公开接口契约与必要安全要求优先于本基线。
>
> **规范强度**：**必须 / 禁止**为相应前提成立时的正确性约束；**优先**为默认选择，有更简单且同样满足需求的实现时可以替代。

---

## 一、Workspace 与 crate 划分

- **必须**：每个 crate 有单一、可说明的职责；crate 之间的依赖方向写入项目文档，并与 `Cargo.toml` 的实际依赖一致。Cargo 只禁止依赖环，不保证方向合理，方向由项目自行约束。
- **必须**：承载领域模型与协议定义的基础 crate 不依赖上层 crate，也不依赖只服务于某个入口的框架（CLI 解析、HTTP 服务、终端界面等）。
- **优先**：二进制 crate 保持薄：只做参数解析、配置装配、运行时启动与退出码转换，业务逻辑放在库 crate 中，便于测试与复用。
- **优先**：workspace 统一管理共用依赖版本（`[workspace.dependencies]`）、lint 配置（`[workspace.lints]`）、edition 与 `rust-version`；成员 crate 继承，不各自漂移。
- **必须**：feature 只做加法；同一依赖图中开启任意 feature 组合都能编译且语义一致，不设计互斥 feature。为测试暴露的能力放在专门的 feature 或 `cfg(test)` 之后，不进入默认构建。
- **禁止**：为“以后可能拆分”预先拆出只有一个使用方、没有独立变化原因的 crate；crate 边界的取舍按 `architecture-reference.md` 评估。

## 二、可见性与公开 API

- **必须**：可见性按需最小化：默认私有，crate 内共享用 `pub(crate)`，只有真正的对外契约才用 `pub`；`pub use` 再导出是有意的 API 设计，不用来掩盖模块结构。
- **必须**：公开 API 不无必要地暴露依赖库的类型；暴露时须意识到这会把依赖的版本升级变成本 crate 的破坏性变更，并在项目文档中写明。
- **必须**：公开函数的错误类型、panic 条件、阻塞与异步语义、线程安全（`Send` / `Sync`）在文档或签名中可见。
- **优先**：需要演进的公开枚举与结构体按需使用 `#[non_exhaustive]`；仅 workspace 内部消费、不对外发布的 crate 不机械添加。
- **禁止**：为测试把内部类型改为 `pub`；测试需要的访问通过 `cfg(test)` 下的模块、`pub(crate)` 或测试专用 feature 提供。

## 三、错误与 panic 边界

- **必须**：库 crate 返回可被调用方判别的错误类型（如用 `thiserror` 定义的枚举），不在库的公开 API 中返回只能打印、无法判别的错误；应用入口层可以使用 `anyhow` 一类的聚合错误，并在跨越边界处补充上下文。
- **必须**：错误转换不丢失根因；需要调用方据此决策的错误种类（可重试、权限、对端拒绝、数据损坏等）在类型上可区分。
- **必须**：panic 只表示程序缺陷（违反了代码自己保证的不变量），不用于可预期的失败（输入非法、I/O 失败、对端异常）。生产路径上的 `unwrap()` / `expect()` 只用于已由代码保证的不变量，`expect` 的消息写明该不变量。
- **必须**：进程退出码与退出决策只由二进制入口负责；库代码不调用 `std::process::exit`。
- **优先**：错误信息描述发生了什么与所处的上下文，不泄露密钥、令牌或用户数据。

## 四、依赖与构建

- **必须**：引入新依赖前核实来源、维护状态、许可证与 MSRV 兼容性；不凭记忆填写版本号或 API。版本约束策略（精确锁定 `=x.y.z` 或语义化范围）由项目统一规定。
- **必须**：二进制产物的 `Cargo.lock` 纳入版本控制；构建与测试在锁定的依赖图上进行。
- **优先**：按实际需要关闭依赖的默认 feature，只开启用到的 feature，以控制编译时间与攻击面；注意 Cargo 的 feature 统一会使一个成员开启的 feature 影响整个依赖图。
- **必须**：`build.rs` 与过程宏不访问网络，不读写工作区之外的路径，构建结果可复现。
- **必须**：MSRV 写在 `rust-version` 中，并有对应的检查入口；使用较新语言或标准库特性前确认不超过 MSRV。

## 五、测试组织

- **优先**：单元测试放在被测模块内的 `#[cfg(test)] mod tests`；集成测试放在 `tests/` 目录，只通过公开 API 测试；公开 API 的示例写成文档测试。
- **必须**：测试辅助代码不进入非测试构建：放在 `cfg(test)`、`dev-dependencies` 或测试专用 feature 之后。
- **必须**：测试不依赖固定 `sleep` 猜测异步完成；时间相关逻辑通过可控时钟或运行时提供的暂停时间能力测试（tokio 见 `rust-tokio-guidelines.md` 第十二节）。
- **必须**：涉及文件系统、网络端口、环境变量的测试互相隔离（临时目录、随机端口、不并行修改进程级状态）；需要真实外部环境的测试有独立的执行入口，默认测试集合不依赖它们。
- **必须**：`cargo test` 默认在同一进程的多个线程里并行运行测试，环境变量、当前目录、文件锁与全局单例等进程级状态为所有测试共享；需要隔离时由测试夹具或独立的测试二进制在结构上保证，新增测试不需要额外步骤就能获得隔离，不依赖每个测试手动调用守卫。测试中派生子进程时，子进程在 `exec` 之前继承其他线程打开的文件描述符（包括 `flock` 锁），断言锁状态的测试须与派生子进程的测试隔离。
- **必须**：偶发失败的测试按缺陷处理：给出复现率并归因后修复，不用重试、延长超时或放宽断言掩盖；断言只依赖契约保证的结果，不依赖调度、采样时机等瞬时状态。
- **优先**：覆盖率只用于发现遗漏，验收以关键行为与风险覆盖为准。

## 六、持续检查

- **必须**：项目写明并实际运行格式、lint 与测试门禁，例如 `cargo fmt --all --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`；尚未落地或未运行的检查如实标为待落实，不宣称已具备门禁。
- **必须**：局部放宽 lint 时就近说明理由；工具链支持时优先使用带 `reason` 的 `#[expect(...)]`，使不再需要的豁免能被发现。禁止为通过门禁而大面积 `#[allow(...)]`。
- **优先**：依赖方向、禁用依赖与许可证可通过工具检查落地（如 `cargo tree`、`cargo deny`）；没有落地的检查不写成门禁。
