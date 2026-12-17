#![cfg(target_os = "linux")]
//! 第二轮独立复审（docs/review-report/20261216-224330-logic-worktree.md）的正式回归测试。
//!
//! 所有文件系统状态位于 TempDir 沙箱；子进程的 HOME 与 XDG 目录均指向沙箱。
//! 可能阻塞的运行均在有限时间内终止并回收子进程，测试本身不会无限挂起。

#[allow(dead_code, reason = "共享沙箱辅助函数，本测试二进制只使用其中一部分")]
mod common;
use common::*;
use std::fs;
use std::os::unix::fs::FileTypeExt;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// 运行 `dustoff -c <config> run --dry-run`，超过 `limit` 仍未结束则终止子进程并报错。
fn dry_run_bounded(
    sandbox: &Sandbox,
    limit: Duration,
) -> Result<Output, Box<dyn std::error::Error>> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_dustoff"))
        .env("HOME", sandbox.home())
        .env("XDG_CONFIG_HOME", sandbox.home().join(".config"))
        .arg("-c")
        .arg(sandbox.config())
        .args(["run", "--dry-run"])
        .current_dir(sandbox.root())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let started = Instant::now();
    loop {
        if child.try_wait()?.is_some() {
            return Ok(child.wait_with_output()?);
        }
        if started.elapsed() > limit {
            child.kill()?;
            let _ = child.wait();
            return Err(format!("预演超过 {limit:?} 仍未结束（已终止子进程）").into());
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn mkfifo(path: &Path) -> TestResult {
    let status = Command::new("mkfifo").arg(path).status()?;
    if !status.success() {
        return Err(format!("mkfifo 失败: {status}").into());
    }
    Ok(())
}

/// 第一次运行建立日志与清单，随后把清单替换为 FIFO（无写端）。
#[test]
fn l05_fifo_in_the_manifest_name_is_refused_without_blocking() -> TestResult {
    let sandbox = Sandbox::new()?;
    sandbox.write_config(&sandbox.default_config_body())?;
    let logs = sandbox.log_dir();
    fs::create_dir_all(&logs)?;
    let manifest = logs.join("dustoff-log-manifest.json");
    mkfifo(&manifest)?;

    let output = dry_run_bounded(&sandbox, Duration::from_secs(20))?;
    let (stdout, stderr) = text(&output);
    assert_eq!(code(&output), 0, "stdout: {stdout}\nstderr: {stderr}");
    assert!(stderr.contains("运行日志不可用"), "{stderr}");
    let kind = fs::symlink_metadata(&manifest)?.file_type();
    assert!(kind.is_fifo(), "FIFO 不得被替换或改写");
    assert!(
        !logs.join("dustoff.log").exists(),
        "不得在降级时创建活动日志"
    );
    Ok(())
}

/// 配置路径为 FIFO 时，配置读取不得阻塞；配置无效，退出码为 1。
#[test]
fn l05_fifo_as_config_file_is_refused_without_blocking() -> TestResult {
    let sandbox = Sandbox::new()?;
    mkfifo(&sandbox.config())?;
    let output = dry_run_bounded(&sandbox, Duration::from_secs(20))?;
    let (stdout, stderr) = text(&output);
    assert_eq!(code(&output), 1, "stdout: {stdout}\nstderr: {stderr}");
    assert!(stdout.is_empty(), "{stdout}");
    Ok(())
}

/// 扫描根名称含换行并伪装成另一条诊断时，任何输出通道都不得出现伪造的独立行。
/// TOML 中的 `\n` 转义在解析后成为真实换行，配置本身仍然有效。
fn forged_scan_root_config(sandbox: &Sandbox) -> TestResult {
    let body = r#"scan_roots = ["{root}/projects", "{root}/bad\nFAKE reason=扫描根不存在"]
default_idle_time = "72h"
[logging]
log_dir = "{root}/logs"
"#;
    sandbox.write_config(body)?;
    Ok(())
}

#[test]
fn l07_forged_issue_path_cannot_split_stdout_or_the_run_log() -> TestResult {
    let sandbox = Sandbox::new()?;
    forged_scan_root_config(&sandbox)?;
    let output = sandbox.dry_run()?;
    let (stdout, stderr) = text(&output);
    assert!(
        stdout.lines().all(|line| !line.starts_with("FAKE")),
        "stdout 出现伪造行: {stdout}"
    );
    assert!(
        stderr.lines().all(|line| !line.starts_with("FAKE")),
        "stderr 出现伪造行: {stderr}"
    );
    let log = fs::read_to_string(sandbox.log_dir().join("dustoff.log"))?;
    assert!(
        log.lines().all(|line| !line.starts_with("FAKE")),
        "运行日志出现伪造行: {log}"
    );
    let issue = log
        .lines()
        .find(|line| line.contains("发现事项"))
        .ok_or("运行日志应记录发现事项")?;
    assert!(
        issue.contains("\\n"),
        "换行须以可见转义保留在同一事件内: {issue}"
    );
    Ok(())
}

#[test]
fn l07_forged_issue_path_cannot_split_verbose_stderr() -> TestResult {
    let sandbox = Sandbox::new()?;
    forged_scan_root_config(&sandbox)?;
    let output = sandbox.dustoff(&["-v", "run", "--dry-run"])?;
    let (_stdout, stderr) = text(&output);
    assert!(
        stderr.lines().all(|line| !line.starts_with("FAKE")),
        "详细诊断出现伪造行: {stderr}"
    );
    Ok(())
}

/// 排除目录 `target/secret` 内仅有 release 证据，其内部 `debug` 项为变量：符号链接或普通文件。
fn excluded_profile_layout(sandbox: &Sandbox, interior_debug_is_symlink: bool) -> TestResult {
    let projects = sandbox.projects();
    let demo = projects.join("demo");
    let secret = demo.join("target/secret");
    fs::create_dir_all(secret.join("release/deps"))?;
    fs::write(demo.join("Cargo.toml"), "[package]\nname = \"demo\"\n")?;
    fs::write(secret.join("release/.cargo-lock"), b"")?;
    fs::write(secret.join("release/deps/x.rlib"), b"rlib")?;
    if interior_debug_is_symlink {
        std::os::unix::fs::symlink(secret.join("release"), secret.join("debug"))?;
    } else {
        fs::write(secret.join("debug"), b"plain")?;
    }
    let body = format!(
        "scan_roots = [\"{root}/projects\"]\nexclude_paths = [\"{root}/projects/demo/target/secret\"]\n\
         default_idle_time = \"72h\"\n[logging]\nlog_dir = \"{root}/logs\"\n",
        root = sandbox.root().display()
    );
    fs::write(sandbox.config(), body)?;
    age_tree(&projects, 10)?;
    Ok(())
}

#[test]
fn l04_excluded_interior_content_never_changes_the_outcome() -> TestResult {
    let root_a = Sandbox::new()?;
    excluded_profile_layout(&root_a, true)?;
    let out_a = dry_run_bounded(&root_a, Duration::from_secs(20))?;
    let root_b = Sandbox::new()?;
    excluded_profile_layout(&root_b, false)?;
    let out_b = dry_run_bounded(&root_b, Duration::from_secs(20))?;
    let normalize = |output: &Output, sandbox: &Sandbox| {
        let (stdout, stderr) = text(output);
        (
            code(output),
            stdout.replace(&sandbox.root().display().to_string(), "{root}"),
            stderr.replace(&sandbox.root().display().to_string(), "{root}"),
        )
    };
    let a = normalize(&out_a, &root_a);
    let b = normalize(&out_b, &root_b);
    assert_eq!(a.0, b.0, "退出码不得受排除子树内部影响");
    assert_eq!(a.1, b.1, "报告不得受排除子树内部影响");
    assert!(
        !a.1.contains("secret/debug"),
        "排除子树内部不得被取证: {}",
        a.1
    );
    Ok(())
}

#[test]
fn l04_excluded_subtree_is_not_entered_even_when_unreadable() -> TestResult {
    require_non_root()?;
    use std::os::unix::fs::PermissionsExt;
    let sandbox = Sandbox::new()?;
    excluded_profile_layout(&sandbox, true)?;
    let secret = sandbox.projects().join("demo/target/secret");
    fs::set_permissions(&secret, fs::Permissions::from_mode(0o000))?;
    let output = dry_run_bounded(&sandbox, Duration::from_secs(20));
    fs::set_permissions(&secret, fs::Permissions::from_mode(0o755))?;
    let output = output?;
    let (stdout, stderr) = text(&output);
    assert!(
        !stdout.contains("无法读取")
            && !stderr.contains("无法读取")
            && !stdout.contains("Permission denied")
            && !stderr.contains("Permission denied"),
        "排除子树不得因内部不可读而被访问: stdout={stdout} stderr={stderr}"
    );
    Ok(())
}

/// 写入 Cargo 项目与可核验的 `target/debug` 证据（锁与 deps 同在一个输出目录）。
fn write_cargo_project(dir: &Path) -> TestResult {
    fs::create_dir_all(dir.join("target/debug/deps"))?;
    fs::write(dir.join("Cargo.toml"), "[package]\nname = \"demo\"\n")?;
    fs::write(dir.join("target/debug/.cargo-lock"), b"")?;
    Ok(())
}

/// `projects/real/proj` 为真实项目，`projects/alias` 为指向 `real` 的符号链接。
fn l03_layout(sandbox: &Sandbox) -> TestResult {
    let projects = sandbox.projects();
    write_cargo_project(&projects.join("real/proj"))?;
    std::os::unix::fs::symlink(projects.join("real"), projects.join("alias"))?;
    age_tree(&projects, 10)?;
    Ok(())
}

fn write_l03_config(sandbox: &Sandbox, roots: &[String], excludes: &[String]) -> TestResult {
    let quote = |items: &[String]| {
        items
            .iter()
            .map(|item| format!("\"{item}\""))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let body = format!(
        "scan_roots = [{}]\nexclude_paths = [{}]\ndefault_idle_time = \"72h\"\n[logging]\nlog_dir = \"{}/logs\"\n",
        quote(roots),
        quote(excludes),
        sandbox.root().display()
    );
    fs::write(sandbox.config(), body)?;
    Ok(())
}

#[test]
fn l03_alias_root_into_excluded_directory_is_refused_not_eligible() -> TestResult {
    let sandbox = Sandbox::new()?;
    l03_layout(&sandbox)?;
    let root = sandbox.root().display().to_string();
    write_l03_config(
        &sandbox,
        &[format!("{root}/projects/alias/proj")],
        &[format!("{root}/projects/real")],
    )?;
    let output = dry_run_bounded(&sandbox, Duration::from_secs(20))?;
    let (stdout, stderr) = text(&output);
    assert!(
        stdout.contains("可清理 0 个"),
        "经别名到达排除目录的根不得产生可清理候选: stdout={stdout} stderr={stderr}"
    );
    assert!(
        stdout.contains("符号链接"),
        "拒绝原因应指出沿途链接: {stdout}"
    );
    assert_eq!(code(&output), 2, "无法核实边界属于局部故障");
    Ok(())
}

#[test]
fn l03_marker_in_outer_root_protects_alias_root_in_either_order() -> TestResult {
    for reversed in [false, true] {
        let sandbox = Sandbox::new()?;
        l03_layout(&sandbox)?;
        fs::write(sandbox.projects().join("real/.noclean"), b"")?;
        let root = sandbox.root().display().to_string();
        let real = format!("{root}/projects/real");
        let alias = format!("{root}/projects/alias/proj");
        let roots = if reversed {
            vec![alias, real]
        } else {
            vec![real, alias]
        };
        write_l03_config(&sandbox, &roots, &[])?;
        let output = dry_run_bounded(&sandbox, Duration::from_secs(20))?;
        let (stdout, stderr) = text(&output);
        assert!(
            stdout.contains("可清理 0 个"),
            "外层根标记须保护别名子项目（reversed={reversed}）: stdout={stdout} stderr={stderr}"
        );
    }
    Ok(())
}

#[test]
fn l03_unverifiable_alias_root_stops_every_candidate_conservatively() -> TestResult {
    // 位置无法核实的根可能位于任一候选内部：父候选对独立根的保护无法证明，保守停止全部候选。
    let sandbox = Sandbox::new()?;
    l03_layout(&sandbox)?;
    write_cargo_project(&sandbox.projects().join("other/proj"))?;
    age_tree(&sandbox.projects(), 10)?;
    let root = sandbox.root().display().to_string();
    write_l03_config(
        &sandbox,
        &[
            format!("{root}/projects/alias/proj"),
            format!("{root}/projects/other/proj"),
        ],
        &[],
    )?;
    let output = dry_run_bounded(&sandbox, Duration::from_secs(20))?;
    let (stdout, stderr) = text(&output);
    assert!(
        stdout.contains("可清理 0 个") && stdout.contains("位置无法核实"),
        "无关根的候选也须停止并说明原因: stdout={stdout} stderr={stderr}"
    );
    assert_eq!(code(&output), 2);
    Ok(())
}

#[test]
fn l03_missing_root_is_proven_absent_and_does_not_stop_other_roots() -> TestResult {
    // 对照：不存在的根位置已证明不含内容，不影响其他根的候选。
    let sandbox = Sandbox::new()?;
    write_cargo_project(&sandbox.projects().join("other/proj"))?;
    age_tree(&sandbox.projects(), 10)?;
    let root = sandbox.root().display().to_string();
    write_l03_config(
        &sandbox,
        &[
            format!("{root}/projects/missing/proj"),
            format!("{root}/projects/other/proj"),
        ],
        &[],
    )?;
    let output = dry_run_bounded(&sandbox, Duration::from_secs(20))?;
    let (stdout, stderr) = text(&output);
    assert!(
        stdout.contains("可清理 1 个"),
        "不存在的根不得停止其他候选: stdout={stdout} stderr={stderr}"
    );
    assert_eq!(code(&output), 2, "不存在的根仍须报告");
    Ok(())
}

#[test]
fn l03_exclusion_reached_through_an_alias_to_an_ancestor_prunes_the_root() -> TestResult {
    let sandbox = Sandbox::new()?;
    l03_layout(&sandbox)?;
    let root = sandbox.root().display().to_string();
    write_l03_config(
        &sandbox,
        &[format!("{root}/projects/real/proj")],
        &[format!("{root}/projects/alias")],
    )?;
    let output = dry_run_bounded(&sandbox, Duration::from_secs(20))?;
    let (stdout, stderr) = text(&output);
    assert!(
        stdout.contains("可清理 0 个") && stdout.contains("位于全局排除路径下"),
        "经别名排除的祖先须排除其下的根: stdout={stdout} stderr={stderr}"
    );
    assert_eq!(code(&output), 0, "排除剪枝不是故障");
    Ok(())
}

#[test]
fn l03_control_exclusions_match_by_path_segment_at_any_depth() -> TestResult {
    let sandbox = Sandbox::new()?;
    let projects = sandbox.projects();
    write_cargo_project(&projects.join("a/b/c/proj"))?;
    write_cargo_project(&projects.join("a/bx/unused"))?;
    age_tree(&projects, 10)?;
    let root = sandbox.root().display().to_string();
    // 同名前缀的兄弟排除项不得影响 a/b/c/proj。
    write_l03_config(
        &sandbox,
        &[format!("{root}/projects/a/b/c/proj")],
        &[format!("{root}/projects/a/bx")],
    )?;
    let output = dry_run_bounded(&sandbox, Duration::from_secs(20))?;
    let (stdout, stderr) = text(&output);
    assert!(
        stdout.contains("可清理 1 个"),
        "按分量比较，兄弟前缀排除不得命中: stdout={stdout} stderr={stderr}"
    );
    // 祖先 a/b 排除后，深层根须整体剪枝。
    write_l03_config(
        &sandbox,
        &[format!("{root}/projects/a/b/c/proj")],
        &[format!("{root}/projects/a/b")],
    )?;
    let output = dry_run_bounded(&sandbox, Duration::from_secs(20))?;
    let (stdout, stderr) = text(&output);
    assert!(
        stdout.contains("可清理 0 个") && stdout.contains("位于全局排除路径下"),
        "深层根的祖先被排除时须剪枝: stdout={stdout} stderr={stderr}"
    );
    assert_eq!(code(&output), 0);
    Ok(())
}

/// 日志目录内容快照：文件名与普通文件字节，用于断言拒绝前后没有任何副作用。
fn dir_state(dir: &Path) -> std::io::Result<std::collections::BTreeMap<String, Option<Vec<u8>>>> {
    let mut out = std::collections::BTreeMap::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let bytes = if entry.file_type()?.is_file() {
            Some(fs::read(entry.path())?)
        } else {
            None
        };
        out.insert(name, bytes);
    }
    Ok(out)
}

/// 日志目录 `logs` 与别名 `alias -> logs`；`seed_active` 时已有用户写入的活动日志。
fn l02_layout(sandbox: &Sandbox, history: &str, seed_active: bool) -> TestResult {
    let logs = sandbox.log_dir();
    fs::create_dir_all(&logs)?;
    if seed_active {
        fs::write(logs.join("dustoff.log"), b"USER-ACTIVE\n")?;
    }
    std::os::unix::fs::symlink(&logs, sandbox.root().join("alias"))?;
    let root = sandbox.root().display().to_string();
    let body = format!(
        "scan_roots = [\"{root}/projects\"]\ndefault_idle_time = \"72h\"\n\
         [logging]\nlog_dir = \"{root}/logs\"\nhistory_file = \"{}\"\n",
        history.replace("{root}", &root)
    );
    fs::write(sandbox.config(), body)?;
    Ok(())
}

/// 断言拒绝发生在任何副作用之前：退出码 1、日志目录与活动日志字节不变、未创建实例锁。
fn assert_conflict_refused(
    sandbox: &Sandbox,
    before: &std::collections::BTreeMap<String, Option<Vec<u8>>>,
) -> TestResult {
    let output = dry_run_bounded(sandbox, Duration::from_secs(20))?;
    let (stdout, stderr) = text(&output);
    assert_eq!(
        code(&output),
        1,
        "运行文件冲突应为配置错误: stdout={stdout} stderr={stderr}"
    );
    assert!(
        stderr.contains("运行文件路径冲突"),
        "应指出运行文件路径冲突: {stderr}"
    );
    assert_eq!(
        dir_state(&sandbox.log_dir())?,
        *before,
        "拒绝前后日志目录必须不变"
    );
    assert!(
        !sandbox
            .home()
            .join(".local/share/dustoff/dustoff.lock")
            .exists(),
        "实例锁不得在冲突检查之前创建"
    );
    Ok(())
}

#[test]
fn l02_alias_of_the_active_log_as_history_is_refused() -> TestResult {
    let sandbox = Sandbox::new()?;
    l02_layout(&sandbox, "{root}/alias/dustoff.log", true)?;
    let before = dir_state(&sandbox.log_dir())?;
    assert_conflict_refused(&sandbox, &before)
}

#[test]
fn l02_missing_history_at_the_active_name_through_alias_is_refused() -> TestResult {
    let sandbox = Sandbox::new()?;
    l02_layout(&sandbox, "{root}/alias/dustoff.log", false)?;
    let before = dir_state(&sandbox.log_dir())?;
    assert!(!before.contains_key("dustoff.log"));
    assert_conflict_refused(&sandbox, &before)
}

#[test]
fn l02_missing_history_at_a_future_rotation_number_through_alias_is_refused() -> TestResult {
    let sandbox = Sandbox::new()?;
    l02_layout(&sandbox, "{root}/alias/dustoff.log.1", true)?;
    let before = dir_state(&sandbox.log_dir())?;
    assert!(!before.contains_key("dustoff.log.1"));
    assert_conflict_refused(&sandbox, &before)
}

#[test]
fn l02_existing_run_named_file_through_alias_is_refused() -> TestResult {
    let sandbox = Sandbox::new()?;
    l02_layout(&sandbox, "{root}/alias/dustoff.log.1", true)?;
    fs::write(sandbox.log_dir().join("dustoff.log.1"), b"USER-OLD\n")?;
    let before = dir_state(&sandbox.log_dir())?;
    assert_conflict_refused(&sandbox, &before)
}

#[test]
fn l02_manifest_tmp_and_log_lock_names_through_alias_are_refused() -> TestResult {
    for name in [
        "dustoff-log-manifest.json",
        "dustoff-log-manifest.json.tmp",
        "dustoff-log.lock",
    ] {
        let sandbox = Sandbox::new()?;
        l02_layout(&sandbox, &format!("{{root}}/alias/{name}"), true)?;
        let before = dir_state(&sandbox.log_dir())?;
        assert_conflict_refused(&sandbox, &before)?;
    }
    Ok(())
}

#[test]
fn l02_legal_independent_history_path_is_accepted_as_control() -> TestResult {
    let sandbox = Sandbox::new()?;
    l02_layout(&sandbox, "{root}/history/h.jsonl", true)?;
    let output = dry_run_bounded(&sandbox, Duration::from_secs(20))?;
    let (stdout, stderr) = text(&output);
    assert_eq!(
        code(&output),
        0,
        "独立历史路径应通过: stdout={stdout} stderr={stderr}"
    );
    assert!(
        !sandbox.root().join("history/h.jsonl").exists(),
        "预演不写历史文件"
    );
    Ok(())
}

/// L-01：清单（版本 2）登记的活动日志身份与用户新建的同名文件相同（`dev`/`ino` 复用），
/// 但文件没有对应的归属令牌时，Dustoff 不得接管该文件，不得追加、轮转或清退其内容。
/// 清单是合法的版本 2：测试不依赖拒绝旧格式。更多令牌场景见 `run_log_ownership` 的 `l01_*`。
#[test]
fn l01_reused_identity_of_a_user_active_file_is_not_adopted() -> TestResult {
    use std::os::unix::fs::MetadataExt;
    let sandbox = Sandbox::new()?;
    let logs = sandbox.log_dir();
    fs::create_dir_all(&logs)?;
    let active = logs.join("dustoff.log");
    // 超过 1 MiB 下限，单次预演即可触发轮转。
    let user_bytes = vec![b'U'; 1536 * 1024];
    fs::write(&active, &user_bytes)?;
    let meta = fs::metadata(&active)?;
    let manifest = format!(
        "{{\"format\":\"dustoff-log-manifest\",\"version\":2,\"next_seq\":1,\
         \"active\":{{\"token\":\"0123456789abcdef0123456789abcdef\",\"dev\":{},\"ino\":{}}},\
         \"pending\":null,\"rotated\":[]}}",
        meta.dev(),
        meta.ino()
    );
    fs::write(logs.join("dustoff-log-manifest.json"), &manifest)?;
    sandbox.write_config(
        "scan_roots = [\"{root}/projects\"]\ndefault_idle_time = \"72h\"\n\
         [logging]\nlog_dir = \"{root}/logs\"\nmax_log_size_mb = 1\n",
    )?;
    let output = dry_run_bounded(&sandbox, Duration::from_secs(20))?;
    let (_, stderr) = text(&output);
    assert!(stderr.contains("运行日志不可用"), "应降级并报告: {stderr}");
    assert_eq!(fs::read(&active)?, user_bytes, "用户文件不得被追加或轮转");
    assert!(
        !logs.join("dustoff.log.1").exists(),
        "用户文件不得成为运行日志轮转文件"
    );
    assert_eq!(
        fs::read(logs.join("dustoff-log-manifest.json"))?,
        manifest.as_bytes(),
        "清单原样保留"
    );
    Ok(())
}

/// 权限屏障：把目录设为 mode 000，任何对其内部的访问都会以 `Permission denied` 暴露。
/// 离开作用域时恢复权限，使临时目录能够被清理。
struct Barrier(std::path::PathBuf);

impl Barrier {
    fn raise(path: &Path) -> std::io::Result<Self> {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o000))?;
        Ok(Self(path.to_path_buf()))
    }
}

impl Drop for Barrier {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
    }
}

/// 权限屏障对 root 无效：以 root 运行时无法证明“未访问”，必须失败而不是静默通过。
fn require_non_root() -> TestResult {
    let status = fs::read_to_string("/proc/self/status")?;
    let euid = status
        .lines()
        .find_map(|line| line.strip_prefix("Uid:"))
        .and_then(|rest| rest.split_whitespace().nth(1))
        .ok_or("无法读取有效用户号")?;
    assert_ne!(euid, "0", "访问边界测试依赖权限屏障，须以非 root 用户运行");
    Ok(())
}

fn assert_no_access_beyond_the_barrier(stdout: &str, stderr: &str) {
    assert!(
        !stdout.contains("Permission denied") && !stderr.contains("Permission denied"),
        "屏障之后的路径被访问: stdout={stdout} stderr={stderr}"
    );
}

#[test]
fn l03_link_ancestor_is_refused_before_anything_beneath_it_is_touched() -> TestResult {
    require_non_root()?;
    let sandbox = Sandbox::new()?;
    l03_layout(&sandbox)?;
    let root = sandbox.root().display().to_string();
    write_l03_config(&sandbox, &[format!("{root}/projects/alias/proj")], &[])?;
    // 链接目标的内部不可访问：若实现先读取完整路径的元数据，会在此处暴露。
    let _barrier = Barrier::raise(&sandbox.projects().join("real"))?;
    let output = dry_run_bounded(&sandbox, Duration::from_secs(20))?;
    let (stdout, stderr) = text(&output);
    assert_no_access_beyond_the_barrier(&stdout, &stderr);
    assert!(stdout.contains("符号链接"), "{stdout}");
    assert_eq!(code(&output), 2);
    Ok(())
}

#[test]
fn l03_excluded_ancestor_prunes_before_its_unreadable_descendants_are_touched() -> TestResult {
    require_non_root()?;
    let sandbox = Sandbox::new()?;
    let projects = sandbox.projects();
    write_cargo_project(&projects.join("ex/sub/proj"))?;
    age_tree(&projects, 10)?;
    let root = sandbox.root().display().to_string();
    write_l03_config(
        &sandbox,
        &[format!("{root}/projects/ex/sub/proj")],
        &[format!("{root}/projects/ex")],
    )?;
    let _barrier = Barrier::raise(&projects.join("ex/sub"))?;
    let output = dry_run_bounded(&sandbox, Duration::from_secs(20))?;
    let (stdout, stderr) = text(&output);
    assert_no_access_beyond_the_barrier(&stdout, &stderr);
    assert!(stdout.contains("位于全局排除路径下"), "{stdout}");
    assert_eq!(code(&output), 0, "排除剪枝不是故障");
    Ok(())
}

#[test]
fn l03_outer_root_marker_prunes_before_deeper_components_are_touched() -> TestResult {
    require_non_root()?;
    let sandbox = Sandbox::new()?;
    let projects = sandbox.projects();
    write_cargo_project(&projects.join("outer/sub/proj"))?;
    fs::write(projects.join("outer/.noclean"), b"")?;
    age_tree(&projects, 10)?;
    let root = sandbox.root().display().to_string();
    // 两种根顺序：外层根的标记都在读取更深分量之前生效，且独立内层根的拒绝不撤销父级保护。
    for reversed in [false, true] {
        let outer = format!("{root}/projects/outer");
        let inner = format!("{root}/projects/outer/sub/proj");
        let roots = if reversed {
            vec![inner, outer]
        } else {
            vec![outer, inner]
        };
        write_l03_config(&sandbox, &roots, &[])?;
        let barrier = Barrier::raise(&projects.join("outer/sub"))?;
        let output = dry_run_bounded(&sandbox, Duration::from_secs(20))?;
        drop(barrier);
        let (stdout, stderr) = text(&output);
        assert_no_access_beyond_the_barrier(&stdout, &stderr);
        assert!(
            stdout.contains("可清理 0 个"),
            "reversed={reversed}: {stdout}"
        );
        assert_eq!(code(&output), 0, "标记剪枝不是故障 reversed={reversed}");
    }
    Ok(())
}

/// `target/debug` 为有效证据，另有一个同级目录 `name` 作为受保护或异常分支。
fn valid_target_with_sibling(sandbox: &Sandbox, name: &str) -> TestResult {
    let demo = sandbox.projects().join("demo");
    write_cargo_project(&demo)?;
    fs::create_dir_all(demo.join("target").join(name))?;
    age_tree(&sandbox.projects(), 10)?;
    Ok(())
}

#[test]
fn l04_valid_evidence_coexists_with_an_excluded_unreadable_branch() -> TestResult {
    require_non_root()?;
    for name in ["a-secret", "z-secret"] {
        let sandbox = Sandbox::new()?;
        valid_target_with_sibling(&sandbox, name)?;
        let root = sandbox.root().display().to_string();
        write_l03_config(
            &sandbox,
            &[format!("{root}/projects")],
            &[format!("{root}/projects/demo/target/{name}")],
        )?;
        let branch = sandbox.projects().join("demo/target").join(name);
        fs::create_dir_all(branch.join("debug"))?;
        let _barrier = Barrier::raise(&branch)?;
        let output = dry_run_bounded(&sandbox, Duration::from_secs(20))?;
        let (stdout, stderr) = text(&output);
        assert_no_access_beyond_the_barrier(&stdout, &stderr);
        assert!(
            !stdout.contains("身份证据"),
            "受保护分支不是证据故障 {name}: {stdout}"
        );
        assert!(
            stdout.contains("候选 1 个"),
            "有效证据应使 target 成为候选 {name}: {stdout}"
        );
        assert_eq!(code(&output), 0, "{name}: {stdout}{stderr}");
    }
    Ok(())
}

#[test]
fn l04_valid_evidence_never_masks_a_link_output_dir_in_any_name_order() -> TestResult {
    for name in ["a-link", "z-link"] {
        let sandbox = Sandbox::new()?;
        valid_target_with_sibling(&sandbox, name)?;
        let outside = sandbox.root().join("outside");
        fs::create_dir_all(&outside)?;
        std::os::unix::fs::symlink(
            &outside,
            sandbox
                .projects()
                .join("demo/target")
                .join(name)
                .join("debug"),
        )?;
        let root = sandbox.root().display().to_string();
        write_l03_config(&sandbox, &[format!("{root}/projects")], &[])?;
        let output = dry_run_bounded(&sandbox, Duration::from_secs(20))?;
        let (stdout, stderr) = text(&output);
        assert!(
            stdout.contains("身份证据路径不安全") && stdout.contains("可清理 0 个"),
            "有效证据不得掩盖链接输出目录 {name}: {stdout}{stderr}"
        );
        assert_eq!(code(&output), 2, "{name}");
    }
    Ok(())
}

/// 目录权限 `r--`：可以列出条目，但不能对其中的条目取元数据，用于制造“元数据读取失败”。
struct ReadOnlyListing(std::path::PathBuf);

impl ReadOnlyListing {
    fn raise(path: &Path) -> std::io::Result<Self> {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o444))?;
        Ok(Self(path.to_path_buf()))
    }
}

impl Drop for ReadOnlyListing {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
    }
}

#[test]
fn exclusion_identity_read_failure_is_a_fault_and_not_reported_as_an_exclusion() -> TestResult {
    require_non_root()?;
    let sandbox = Sandbox::new()?;
    let projects = sandbox.projects();
    fs::create_dir_all(projects.join("box/a"))?;
    fs::create_dir_all(projects.join("box/b"))?;
    // 排除路径必须真实存在，才会建立对象身份集合并对其他目录做身份比较。
    let excluded = sandbox.root().join("excluded");
    fs::create_dir_all(&excluded)?;
    let root = sandbox.root().display().to_string();
    write_l03_config(
        &sandbox,
        &[format!("{root}/projects")],
        &[excluded.display().to_string()],
    )?;
    let _listing = ReadOnlyListing::raise(&projects.join("box"))?;
    let output = dry_run_bounded(&sandbox, Duration::from_secs(20))?;
    let (stdout, stderr) = text(&output);
    assert!(
        stdout.contains("无法核验") && !stdout.contains("box/a  位于全局排除路径下"),
        "读取失败不得被报告为排除: {stdout}{stderr}"
    );
    assert_eq!(
        code(&output),
        2,
        "元数据读取失败是局部故障: {stdout}{stderr}"
    );
    Ok(())
}
