# `dustoff` 需求与架构规格书（V1.0）

## 1. 项目概述

**`dustoff`** 是一个面向 **Linux** 与 **Windows** 双平台的自动化编程项目构建产物定时清理工具，使用 **Rust** 编写并编译为单一可执行二进制文件。

核心目标：后台静默、安全地定期扫描开发目录，识别各类编程项目的构建产物目录（如 Rust 的 `target`、C++ 的 `build`、Node 的 `node_modules` 等），按**产物目录自身的闲置时间**自动执行永久清理，并持久化记录清理历史以供审计与统计。

### 1.1 技术底座约束
* 必须基于开源 Rust 库 **`kondo-lib`** 复用其对 20+ 种主流项目类型的识别能力。
* **禁止修改或 fork `kondo` / `kondo-lib` 源码**；对于 `kondo-lib` 未覆盖的产物目录，通过本项目自身的配置化自定义规则引擎进行补充，并在内部统一数据结构。

### 1.2 明确的非目标（Non-Goals — 严禁实现）
为保持 V1 精简稳定，AI 实现时**不要**添加以下功能：
1. **不提供**系统服务 / 定时任务的一键注册与卸载功能（如 `install` / `uninstall`、写入 `systemd` 或 Windows 注册表/任务计划程序）。用户会自行将 `dustoff` 注册为系统服务。
2. **不使用**操作系统回收站；清理方式一律为直接永久删除。
3. **不发送**任何桌面通知（Desktop Notification）；后台运行保持完全静默，仅记录文件日志。
4. V1 **不实现**最小体积门槛过滤、磁盘剩余空间水位触发、以及自定义外部清理命令（如调用 `cargo clean`）。

---

## 2. 命令行接口规范（CLI Specification）

可执行文件名：`dustoff`

### 2.1 全局选项
* `-c, --config <PATH>`：显式指定配置文件路径。若未指定，则回退至系统标准配置目录：
  * Linux: `$XDG_CONFIG_HOME/dustoff/config.toml`（默认 `~/.config/dustoff/config.toml`）
  * Windows: `%APPDATA%\dustoff\config.toml`
* `-v, --verbose`：提高控制台日志输出级别（如显示 `DEBUG` 信息，主要用于手动调试）。

### 2.2 子命令定义

| 子命令 | 说明 | 参数 | 行为约束 |
| :--- | :--- | :--- | :--- |
| `dustoff run` | 单次扫描与清理 | `--dry-run` | 加载配置 -> 获取单实例锁 -> 执行一轮扫描/评估/清理 -> 释放锁并退出。配置解析失败时返回非零退出码。 |
| `dustoff daemon` | 常驻前台定时循环 | `--dry-run` | 启动时严格校验配置（失败则立即退出）；随后按 `check_interval` 周期唤醒执行清理。监听 `Ctrl+C` / `SIGTERM`，支持优雅退出。 |
| `dustoff history` | 查询清理历史与统计 | `--limit <N>`（默认 20）<br>`--all`<br>`--json` | 读取 JSONL 历史文件，输出最近清理记录明细，并在末尾汇总：总清理次数、成功次数、累计释放总空间（人类可读格式，如 `42.65 GB`）。 |
| `dustoff init` | 生成默认配置文件 | `--force`（可选，默认 `false`） | 在 `--config` 指定路径或默认配置路径生成带详尽中文注释的 `config.toml` 模板。若目标文件已存在且未传 `--force`，则报错退出，防止覆盖已有配置。 |

---

## 3. 配置文件规范与热加载机制

配置文件采用 **TOML** 格式，时间字段支持人类可读时长字符串（如 `"10m"`, `"24h"`, `"7d"`）。

### 3.1 完整配置结构示例

```toml
# 必填：需要递归扫描的根目录列表（支持 ~ 展开为当前用户主目录）
scan_roots = [
  "~/Projects",
  "D:/Code",
]

# 可选：全局排除路径列表（命中该目录及其子目录将被跳过）
exclude_paths = [
  "~/Projects/important-archive",
]

# daemon 模式下的轮询检查间隔（默认 "10m"）
check_interval = "10m"

# 全局默认闲置阈值：产物目录超过此时长未发生变动则触发清理（默认 "72h"）
default_idle_time = "72h"

# 安全冷却底线（硬性防护，不可关闭，校验下限不得低于 "1m"，默认 "10m"）
# 任何产物目录在冷却底线内有变动，一律强制跳过
safety_cooldown = "10m"

# 项目根目录豁免标记文件名（存在该文件的项目整体跳过，默认 ".noclean"）
ignore_marker = ".noclean"

# 可选：自定义运行日志目录与清理历史文件路径（留空则使用平台标准数据目录）
# Linux 默认数据目录：~/.local/share/dustoff/
# Windows 默认数据目录：%LOCALAPPDATA%\dustoff\
[logging]
log_dir = ""               # 运行日志所在目录（自动按大小轮转）
history_file = ""          # 清理历史 JSONL 文件路径
max_log_size_mb = 10       # 单个运行日志文件上限（MB）
max_log_files = 5          # 保留的历史运行日志文件数量

# 可选：按 kondo-lib 识别的项目类型覆盖闲置时间（键名大小写不敏感）
# 未列出的类型自动继承 default_idle_time
[type_overrides]
cargo = "72h"
node = "168h"
cmake = "48h"
gradle = "72h"
maven = "72h"
python = "168h"

# 可选：补充 kondo-lib 未覆盖的自定义清理规则
[[custom_rules]]
name = "cmake-clion"
anchors = ["CMakeLists.txt"]         # 项目根目录下存在任意一个锚点文件即命中
targets = ["cmake-build-*", "out"]   # 相对项目根目录的产物目录名（支持通配符）
idle_time = "48h"                    # 可选，不填则继承 default_idle_time
```

### 3.2 热加载规则（仅 `daemon` 模式）
* **启动阶段**：首次启动必须成功加载并校验配置；若文件不存在、语法错误或校验失败（如 `scan_roots` 为空、`safety_cooldown < 1m`），必须打印明确错误并以非零状态码退出。
* **运行阶段**：每一轮定时器唤醒执行前，重新读取并校验配置文件。
  * 若加载成功：立即使用最新配置执行本轮清理（包括新生效的 `check_interval`、新规则、新闲置时间）。
  * 若读取或校验失败：写入一条 `ERROR` 级别运行日志，**沿用上一次有效配置继续执行本轮任务**，不得导致守护进程崩溃或退出。

---

## 4. 核心处理流水线与业务规则

每一轮清理（无论是 `run` 还是 `daemon` 单次唤醒）必须严格按以下 6 步流水线执行：

### 步骤 1：单实例互斥锁（Singleton Lock）
* 在系统临时目录或应用数据目录下创建进程级锁文件（如 `dustoff.lock`），采用跨平台非阻塞排他文件锁（Windows/Linux 均需支持）。
* 若获取锁失败（说明已有另一个 `dustoff` 实例正在运行）：
  * `run` 模式：记录 `WARN` 日志并正常退出（不报错崩溃）。
  * `daemon` 模式：记录 `WARN` 日志并跳过本轮周期，等待下一轮唤醒。

### 步骤 2：双路项目发现与去重（Discovery）
* **来源 A（`kondo-lib` 扫描）**：遍历每个 `scan_roots`，调用 `kondo-lib` 识别项目根目录、项目类型（`ProjectType`）及其对应的产物目录列表。
* **来源 B（自定义规则扫描）**：遍历 `scan_roots`，按 `custom_rules` 匹配包含指定 `anchors` 文件的目录，并在同级目录下按 `targets`（支持 glob 通配符）查找实际存在的子目录。
* **豁免与排除**：
  * 命中 `exclude_paths` 及其子路径的目录直接剪枝，不深入扫描。
  * 项目根目录存在 `ignore_marker`（默认 `.noclean`）文件时，跳过整个项目。
  * 一旦确认某个目录为待清理产物目录，扫描阶段无需继续递归进入该产物目录内部去寻找子项目。
* **统一抽象与去重**：
  * 将两路发现结果统一转换为内部候选结构体 `ArtifactCandidate`：
    * `project_root: PathBuf`
    * `artifact_path: PathBuf`
    * `project_type: String`（如 `"Cargo"`, `"Node"`, 或自定义规则名）
    * `source: DiscoverySource`（`Kondo` | `Custom`）
    * `idle_threshold: Duration`（按规则覆盖 > 类型覆盖 > 全局默认解析得出）
  * 按规范化后的 `artifact_path` 去重。若 `kondo-lib` 与自定义规则命中了同一个产物目录，**以自定义规则优先**（方便用户用自定义规则覆盖默认策略）。

### 步骤 3：产物目录独立活跃度与体积计算（Activity & Sizing）
* **核心口径**：**只看产物目录自身的最后修改时间**，不看项目源码目录的修改时间。
* **独立判定**：若同一项目包含多个产物目录（如同时存在 `node_modules` 和 `dist`），每个产物目录作为独立的 `ArtifactCandidate` 各自计算修改时间并独立判断是否过期。
* **深层递归 `mtime` 原则（关键避坑）**：
  * 严禁仅读取产物目录顶层文件夹本身的 `mtime`（修改深层文件不会更新父目录 `mtime`）。
  * 必须递归遍历该产物目录内部的所有普通文件与子目录（**严禁跟随符号链接**），在**单次遍历中同时完成两件事**：
    1. 计算所有条目 `mtime` 的最大值作为 `latest_mtime`（若目录为空，则取目录自身 `mtime`）。
    2. 累加所有普通文件的字节大小作为 `estimated_bytes`。
* **过期判定**：
  * `idle_duration = now - latest_mtime`（若因时钟偏移出现 `latest_mtime > now`，视 `idle_duration = 0`）。
  * 当且仅当 `idle_duration >= candidate.idle_threshold` 时进入下一步。

### 步骤 4：五重安全防线校验（Safety Guards）
在真正执行删除前，每个待删候选目录必须依次通过全部安全校验：
1. **符号链接红线**：如果 `artifact_path` 本身是符号链接（Linux Symlink / Windows Junction 或 Symlink），**禁止删除或深入**，记录 `WARN` 日志并跳过。
2. **安全冷却底线**：若 `idle_duration < config.safety_cooldown`，强制跳过并记录 `DEBUG`/`INFO` 日志。
3. **路径合法性防呆**：严禁删除磁盘根目录、用户主目录、`scan_roots` 本身，以及不属于 `project_root` 直接/间接子路径的目录。
4. **活跃构建锁检测**：
   * 针对 Rust 项目（或产物目录下存在 `.cargo-lock` 文件时），尝试以非阻塞排他模式探测该锁文件；若探测失败（表明 `cargo`/`rustc`/`rust-analyzer` 正在持有锁），判定为活跃占用，立即跳过并记录 `WARN` 日志。
   * 设计上应将“活跃锁检测器”抽象为可扩展结构，便于后续增加其他工具链的锁文件检测。
5. **Dry-run 拦截**：若启用 `--dry-run`，输出将要清理的产物路径、项目类型、已闲置时长与预计释放空间，**绝不执行删除，也不写入清理历史 JSONL 文件**。

### 步骤 5：跨平台容错删除（Executor）
* 执行**永久删除**（删除整个 `artifact_path` 目录本身，而非仅清空内部内容，构建工具下次会自动重建）。
* **严格禁止跟随符号链接**：递归删除实现中，若遇到内部包含的符号链接，仅解除链接本身，绝不递归删除链接指向的目标目录。
* **Windows 特有容错**：
  * 支持长路径（超过 260 字符的 `node_modules` / Rust 依赖路径）。
  * 若删除某个文件/目录遇到只读属性导致的权限错误，尝试清除只读标志后重试一次。
  * 若因文件被外部进程锁定（如 VS Code、`rust-analyzer`、终端停留在该目录）导致删除失败或部分失败：**不得中断整个程序**，记录 `WARN` 日志与失败原因，标记该条目状态并继续处理下一个候选目录。
* **优雅退出检查（`daemon` 模式）**：每删除完一个完整的产物目录后，检查是否收到退出信号；若已收到，立即中止本轮剩余队列并安全退出（绝不在删除单个目录到一半时粗暴中断）。

### 步骤 6：日志与清理历史落盘（Observability）
* **运行日志**：静默写入轮转日志文件（`INFO` 记录每轮扫描总数、命中数、释放总空间与耗时；`WARN`/`ERROR` 记录跳过原因、Windows 占用锁与配置热加载异常）。
* **清理历史（JSONL）**：每次真实清理（非 `--dry-run`）执行完毕后，向历史文件追加一行合法的 JSON 对象：

```json
{
  "timestamp": "2026-12-16T02:30:05Z",
  "project_root": "/home/user/Projects/demo-rs",
  "artifact_path": "/home/user/Projects/demo-rs/target",
  "project_type": "Cargo",
  "source": "kondo",
  "reclaimed_bytes": 2483027968,
  "idle_seconds": 312400,
  "status": "deleted",
  "error": null
}
```

`status` 枚举值约束：
* `"deleted"`：产物目录已完全删除。
* `"partial"`：因 Windows 文件占用等原因仅删除了部分文件（此时 `reclaimed_bytes` 应尽量反映实际释放量，即删除前体积减去残留体积，`error` 记录具体错误摘要）。
* `"skipped_locked"`：被活跃锁检测拦截或删除前即被强占用跳过（`reclaimed_bytes` 为 `0`）。
* `"failed"`：因其他 I/O 错误完全未能删除（`reclaimed_bytes` 为 `0`，`error` 记录原因）。

---

## 5. 推荐架构与技术选型建议

为保持单二进制精简、极低常驻内存（2~5MB）和最小复杂度，推荐**纯同步阻塞架构**（无需引入重型 `tokio` 异步运行时）：

### 5.1 推荐 Crate 清单
* **核心识别**：`kondo-lib`
* **CLI 解析**：`clap`（derive 特性）
* **序列化与配置**：`serde`, `toml`, `serde_json`, `humantime`, `humantime-serde`
* **路径与文件遍历**：`directories`, `walkdir`, `globset`（或 `glob`）, `shellexpand`（处理 `~` 展开）
* **文件锁与信号**：`fs4`（跨平台文件锁，用于单实例锁与 `.cargo-lock` 探测）, `ctrlc`（配合 `AtomicBool` 与短间隔休眠实现可瞬间响应退出的 daemon 循环）
* **时间与日志**：`chrono`（RFC3339 时间戳）, `tracing`, `tracing-subscriber`（配合按大小轮转的文件写入器，如 `file-rotate`）
* **错误处理**：`anyhow` + `thiserror`
* **测试**：`tempfile`

### 5.2 推荐模块划分
```text
src/
├── main.rs            # 入口与子命令分发
├── cli.rs             # clap 参数定义
├── config.rs          # TOML 配置结构、默认值、路径解析、严格校验与 init 模板
├── lock.rs            # 跨平台单实例进程锁
├── discovery.rs       # kondo-lib 适配 + 自定义规则扫描 + 排除/豁免 + 合并去重
├── activity.rs        # 产物目录内部递归计算最新 mtime 与总体积（不跟随符号链接）
├── safety.rs          # 冷却底线、路径防呆、符号链接拦截、活跃锁（.cargo-lock）探测
├── executor.rs        # 跨平台永久删除（Windows 只读清除、长路径与占用容错）
├── history.rs         # JSONL 读写与 history 子命令统计展示
├── logging.rs         # 轮转运行日志初始化
└── runner.rs          # 单轮流水线编排与 daemon 定时循环（含配置热加载与优雅退出）
```

---

## 6. 验收与自动化测试清单（Acceptance Criteria）

交付代码必须包含覆盖以下场景的单元与集成测试（均使用 `tempfile::TempDir` 在沙箱临时目录中运行，严禁触碰真实用户目录）：

1. **深层 `mtime` 准确性测试**：构造嵌套目录 `target/debug/deps/lib.rlib`，将顶层 `target` 的时间设为 10 天前，但把深层 `lib.rlib` 时间设为 1 分钟前；验证程序判定该产物**未过期**且不被删除。
2. **多产物目录独立判定测试**：同一项目下同时存在 `node_modules`（10 天未动）与 `dist`（1 小时前更新），闲置阈值设为 3 天；验证**仅删除 `node_modules`，保留 `dist`**。
3. **自定义规则与去重测试**：配置匹配 `cmake-build-*` 的自定义规则，验证能正确扫描并删除；当自定义规则与 `kondo-lib` 同时命中同一目录时，验证只处理一次且以自定义规则的闲置时间为准。
4. **豁免与排除测试**：验证 `.noclean` 标记文件与 `exclude_paths` 配置均能可靠阻止清理。
5. **符号链接安全红线测试**：
   * 产物目录本身是指向外部沙箱目录的符号链接 -> 外部目录内容必须毫发无损。
   * 产物目录内部包含指向外部沙箱目录的符号链接 -> 删除产物目录后，外部目录及其文件必须毫发无损。
6. **活跃锁拦截测试**：在测试进程中持有 `target/.cargo-lock` 的文件锁，运行一轮清理 -> 验证该 `target` 被安全跳过且不被删除。
7. **`--dry-run` 零副作用测试**：运行 `run --dry-run` 后，验证过期产物目录仍然存在，且历史 JSONL 文件未被写入。
8. **配置热加载与容错测试**：在 `daemon` 逻辑中模拟修改配置为合法新配置 -> 新配置生效；模拟修改为非法 TOML 语法 -> 不崩溃且继续沿用上一次有效配置。
9. **单实例锁测试**：持有单实例锁文件期间再次启动清理任务 -> 验证第二次启动安全跳过/退出。
10. **只读文件删除容错测试**：在产物目录内放置设置为只读属性的文件 -> 验证清理后整个产物目录能够被彻底删除。
11. **历史统计准确性测试**：执行多次真实清理后，验证 JSONL 文件每行可正确解析为合法 JSON，且 `history` 聚合计算的总次数与总释放字节数准确无误。

