# Dustoff

Dustoff 是一个 Rust 编写的 Linux / Windows 开发目录构建产物清理工具。它按产物自身的闲置时间评估候选，支持预演、历史审计、受限真实单轮清理和 daemon 调度。验证以隔离沙箱和已记录的平台边界为前提。

## 快速开始

1. 复制配置模板 `src/config-template.toml`，在隔离测试目录填写扫描根和独立日志/历史路径。
2. 使用该沙箱配置先运行预演：`cargo run -- -c /path/to/sandbox/config.toml run --dry-run`。预演不删除产物，但会写运行日志。
3. 查看帮助：`cargo run -- --help`；查询显式配置对应的历史：`cargo run -- -c /path/to/sandbox/config.toml history --json`。`init` 会写入配置文件；真实清理会永久删除符合条件的产物，使用前须核对配置并完成预演。
4. 构建与检查命令见[工程基线](docs/engineering/build-and-release.md)。

运行日志默认写入配置的 logging.log_dir。仅预演命令可将 [logging].output 设为 "stdout"，把运行日志事件写到标准输出；预演报告也使用标准输出，因此两者会混合。真实清理和 daemon 必须使用 output = "file"，以保留同步运行审计日志。

## 文档入口

- [用户手册](docs/user-guide/index.md)：安装、配置、预演、清理、定时运行和故障排查。
- [设计入口](docs/design/index.md)：产品边界、架构、命令契约和验收导航。
- [验收规格](docs/design/verification/index.md)：按能力域组织的条件、动作和预期结果。
- [当前状态](docs/state.md)：源码基线、活动任务、已知限制和待验证假设。
- [测试追踪](docs/testing/traceability.md)：当前实测快照、测试映射、覆盖缺口和依赖资格。
- [决策索引](docs/adr/index.md)：关键设计和工程取舍。
- [治理基线](docs/governance/guide-lines.md)：文档组织和生命周期。
