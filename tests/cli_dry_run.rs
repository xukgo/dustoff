//! CLI 端到端测试：`run --dry-run` 的真实进程行为。
//!
//! 每个用例在独立的临时沙箱中运行，子进程的 HOME 与 XDG_CONFIG_HOME 均指向沙箱，
//! 绝不触碰真实用户目录。跨进程锁用 `flock(1)` 在独立 shell 中持有，通过就绪信号同步，
//! 不依赖固定 sleep。
//!
//! 文件身份、挂载与链接语义依赖 Linux 原生行为，相关用例仅在 Linux 上编译运行。

#![cfg(target_os = "linux")]

use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, SystemTime};

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct Sandbox {
    dir: tempfile::TempDir,
}

impl Sandbox {
    fn new() -> io::Result<Self> {
        let dir = tempfile::tempdir()?;
        fs::create_dir_all(dir.path().join("home"))?;
        fs::create_dir_all(dir.path().join("conf"))?;
        fs::create_dir_all(dir.path().join("projects"))?;
        Ok(Self { dir })
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }

    fn home(&self) -> PathBuf {
        self.root().join("home")
    }

    fn projects(&self) -> PathBuf {
        self.root().join("projects")
    }

    fn config(&self) -> PathBuf {
        self.root().join("conf").join("config.toml")
    }

    fn log_dir(&self) -> PathBuf {
        self.root().join("logs")
    }

    /// 写入配置。`{root}` 占位符替换为沙箱根目录的绝对路径。
    fn write_config(&self, body: &str) -> io::Result<()> {
        let text = body.replace("{root}", &self.root().display().to_string());
        fs::write(self.config(), text)
    }

    fn default_config_body(&self) -> String {
        String::from(
            "scan_roots = [\"{root}/projects\"]\ndefault_idle_time = \"72h\"\n[logging]\nlog_dir = \"{root}/logs\"\n",
        )
    }

    fn dustoff(&self, args: &[&str]) -> io::Result<Output> {
        Command::new(env!("CARGO_BIN_EXE_dustoff"))
            .env("HOME", self.home())
            .env("XDG_CONFIG_HOME", self.home().join(".config"))
            .arg("-c")
            .arg(self.config())
            .args(args)
            .current_dir(self.root())
            .output()
    }

    fn dry_run(&self) -> io::Result<Output> {
        self.dustoff(&["run", "--dry-run"])
    }
}

fn text(output: &Output) -> (String, String) {
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn code(output: &Output) -> i32 {
    output.status.code().unwrap_or(-1)
}

/// 候选表中包含 `needle` 的那一行（状态列在前）。路径列在最后，不含尾随空格。
fn candidate_row<'a>(stdout: &'a str, needle: &str) -> Option<&'a str> {
    const STATUS: [&str; 4] = ["可清理", "选择性清理", "跳过(", "故障"];
    stdout
        .lines()
        .find(|line| STATUS.iter().any(|status| line.starts_with(status)) && line.contains(needle))
}

/// 把目录树中的所有条目（含链接本身）的修改时间设为 `days` 天前。目录最后设置。
fn age_tree(root: &Path, days: u64) -> io::Result<()> {
    let when = SystemTime::now() - Duration::from_secs(days * 86_400);
    let mut entries = Vec::new();
    collect(root, &mut entries)?;
    entries.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
    for path in entries {
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        let handle = File::open(&path)?;
        handle.set_modified(when)?;
    }
    File::open(root)?.set_modified(when)?;
    Ok(())
}

fn collect(dir: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        let is_real_dir = fs::symlink_metadata(&path)?.is_dir();
        out.push(path.clone());
        if is_real_dir {
            collect(&path, out)?;
        }
    }
    Ok(())
}

/// 目录树快照：路径、类型、长度、修改时间与只读位。用于证明预演不修改任何内容。
fn snapshot(root: &Path) -> io::Result<Vec<String>> {
    let mut paths = Vec::new();
    collect(root, &mut paths)?;
    let mut lines = Vec::new();
    for path in paths {
        let meta = fs::symlink_metadata(&path)?;
        let kind = if meta.file_type().is_symlink() {
            "link"
        } else if meta.is_dir() {
            "dir"
        } else {
            "file"
        };
        let mtime = meta
            .modified()?
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default();
        lines.push(format!(
            "{}|{kind}|{}|{}|{}",
            path.display(),
            meta.len(),
            mtime.as_nanos(),
            meta.permissions().readonly()
        ));
    }
    lines.sort();
    Ok(lines)
}

/// 构造典型沙箱：过期的 Cargo target 与 Node node_modules。
fn build_expired_projects(sandbox: &Sandbox) -> io::Result<()> {
    let rs = sandbox.projects().join("demo-rs");
    fs::create_dir_all(rs.join("target/debug/deps"))?;
    fs::write(rs.join("Cargo.toml"), "[package]\nname = \"demo\"\n")?;
    File::create(rs.join("target/debug/.cargo-lock"))?;
    fs::write(rs.join("target/debug/deps/lib.rlib"), b"rlib")?;

    let js = sandbox.projects().join("demo-js");
    fs::create_dir_all(js.join("node_modules/left-pad"))?;
    fs::write(js.join("package.json"), "{\"name\":\"demo-js\"}")?;
    fs::write(
        js.join("node_modules/.package-lock.json"),
        "{\"lockfileVersion\":3,\"packages\":{}}",
    )?;
    age_tree(&sandbox.projects(), 10)
}

/// 在独立 shell 中以 `flock -x` 持有锁文件，就绪后返回；丢弃即释放。
struct HeldLock {
    child: Child,
}

impl HeldLock {
    fn acquire(path: &Path) -> io::Result<Self> {
        let mut child = Command::new("sh")
            .arg("-c")
            .arg("exec 9<>\"$1\"; flock -x 9 && echo READY && read _line")
            .arg("sh")
            .arg(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("无法读取持锁进程输出"))?;
        let mut line = String::new();
        BufReader::new(stdout).read_line(&mut line)?;
        if line.trim() != "READY" {
            return Err(io::Error::other(format!("持锁进程未就绪: {line:?}")));
        }
        Ok(Self { child })
    }
}

impl Drop for HeldLock {
    fn drop(&mut self) {
        if let Some(mut stdin) = self.child.stdin.take() {
            let _ = stdin.write_all(b"\n");
        }
        let _ = self.child.wait();
    }
}

#[test]
fn dry_run_lists_expired_candidates_and_changes_nothing() -> TestResult {
    let sandbox = Sandbox::new()?;
    sandbox.write_config(&sandbox.default_config_body())?;
    build_expired_projects(&sandbox)?;
    let before = snapshot(&sandbox.projects())?;

    let output = sandbox.dry_run()?;
    let (stdout, stderr) = text(&output);
    assert_eq!(code(&output), 0, "stdout: {stdout}\nstderr: {stderr}");
    assert!(stdout.contains("demo-rs/target"), "{stdout}");
    assert!(stdout.contains("demo-js/node_modules"), "{stdout}");
    assert!(stdout.contains("未删除任何文件"), "{stdout}");

    assert_eq!(snapshot(&sandbox.projects())?, before, "预演不得修改产物树");
    assert!(
        !sandbox
            .home()
            .join(".local/share/dustoff/history.jsonl")
            .exists(),
        "预演不得创建历史文件"
    );
    Ok(())
}

#[test]
fn deep_fresh_file_keeps_the_whole_artifact() -> TestResult {
    let sandbox = Sandbox::new()?;
    sandbox.write_config(&sandbox.default_config_body())?;
    build_expired_projects(&sandbox)?;
    let fresh = sandbox
        .projects()
        .join("demo-rs/target/debug/deps/lib.rlib");
    fs::write(&fresh, b"updated")?;

    let output = sandbox.dry_run()?;
    let (stdout, _) = text(&output);
    assert_eq!(code(&output), 0);
    let row = candidate_row(&stdout, "demo-rs/target").unwrap_or_default();
    assert!(
        row.starts_with("跳过(安全冷却期内)"),
        "深层新文件须保留整个候选: {stdout}"
    );
    let js = candidate_row(&stdout, "demo-js/node_modules").unwrap_or_default();
    assert!(js.starts_with("可清理"), "{stdout}");
    Ok(())
}

#[test]
fn noclean_marker_protects_project_and_candidate_subtree() -> TestResult {
    let sandbox = Sandbox::new()?;
    sandbox.write_config(&sandbox.default_config_body())?;
    build_expired_projects(&sandbox)?;
    let js = sandbox.projects().join("demo-js");
    fs::write(js.join(".noclean"), b"")?;
    let rs_marker = sandbox.projects().join("demo-rs/target/.noclean");
    fs::write(&rs_marker, b"")?;
    age_tree(&sandbox.projects(), 10)?;

    let output = sandbox.dry_run()?;
    let (stdout, _) = text(&output);
    assert_eq!(code(&output), 0);
    assert!(!stdout.contains("demo-js/node_modules"), "{stdout}");
    assert!(
        stdout.contains("[豁免标记]"),
        "候选内标记须保留整个候选: {stdout}"
    );
    Ok(())
}

#[test]
fn exclude_path_prunes_subtree_without_entering_it() -> TestResult {
    let sandbox = Sandbox::new()?;
    build_expired_projects(&sandbox)?;
    let body = String::from(
        "scan_roots = [\"{root}/projects\"]\nexclude_paths = [\"{root}/projects/demo-rs\"]\n[logging]\nlog_dir = \"{root}/logs\"\n",
    );
    sandbox.write_config(&body)?;

    let output = sandbox.dry_run()?;
    let (stdout, _) = text(&output);
    assert_eq!(code(&output), 0);
    assert!(
        candidate_row(&stdout, "demo-rs/target").is_none(),
        "排除目录内容不得进入候选表: {stdout}"
    );
    assert!(
        stdout.contains("demo-rs"),
        "排除事项须记录在发现事项中: {stdout}"
    );
    assert!(
        candidate_row(&stdout, "demo-js/node_modules").is_some(),
        "{stdout}"
    );
    Ok(())
}

#[test]
fn busy_cargo_lock_in_another_process_skips_candidate() -> TestResult {
    let sandbox = Sandbox::new()?;
    sandbox.write_config(&sandbox.default_config_body())?;
    build_expired_projects(&sandbox)?;
    let lock_path = sandbox.projects().join("demo-rs/target/debug/.cargo-lock");
    let _held = HeldLock::acquire(&lock_path)?;
    let before = snapshot(&sandbox.projects())?;

    let output = sandbox.dry_run()?;
    let (stdout, _) = text(&output);
    assert_eq!(code(&output), 0, "{stdout}");
    let row = candidate_row(&stdout, "demo-rs/target").unwrap_or_default();
    assert!(row.starts_with("跳过(构建锁占用)"), "{stdout}");
    assert_eq!(
        snapshot(&sandbox.projects())?,
        before,
        "探测不得改写锁文件或产物"
    );
    Ok(())
}

#[test]
fn busy_instance_lock_exits_zero_with_warning_only() -> TestResult {
    let sandbox = Sandbox::new()?;
    sandbox.write_config(&sandbox.default_config_body())?;
    build_expired_projects(&sandbox)?;
    let data_dir = sandbox.home().join(".local/share/dustoff");
    fs::create_dir_all(&data_dir)?;
    let _held = HeldLock::acquire(&data_dir.join("dustoff.lock"))?;

    let output = sandbox.dry_run()?;
    let (stdout, stderr) = text(&output);
    assert_eq!(code(&output), 0);
    assert!(
        stdout.is_empty(),
        "竞争跳过不得向标准输出输出候选: {stdout}"
    );
    assert!(
        stderr.contains("WARN") && stderr.contains("实例"),
        "{stderr}"
    );
    assert!(
        !sandbox.log_dir().join("dustoff.log").exists(),
        "竞争时不得打开共享日志"
    );
    Ok(())
}

#[test]
fn busy_log_directory_lock_exits_zero_without_touching_log() -> TestResult {
    let sandbox = Sandbox::new()?;
    sandbox.write_config(&sandbox.default_config_body())?;
    build_expired_projects(&sandbox)?;
    fs::create_dir_all(sandbox.log_dir())?;
    let _held = HeldLock::acquire(&sandbox.log_dir().join("dustoff-log.lock"))?;

    let output = sandbox.dry_run()?;
    let (stdout, stderr) = text(&output);
    assert_eq!(code(&output), 0);
    assert!(stdout.is_empty(), "{stdout}");
    assert!(
        stderr.contains("WARN") && stderr.contains("日志目录"),
        "{stderr}"
    );
    assert!(!sandbox.log_dir().join("dustoff.log").exists());
    Ok(())
}

#[test]
fn invalid_config_is_rejected_with_exit_one() -> TestResult {
    let sandbox = Sandbox::new()?;
    sandbox.write_config("scan_roots = [\"{root}/projects\"]\nexclude_path = [\"x\"]\n")?;
    let output = sandbox.dry_run()?;
    let (_, stderr) = text(&output);
    assert_eq!(code(&output), 1);
    assert!(stderr.contains("ERROR"), "{stderr}");
    Ok(())
}

#[test]
fn explicit_missing_config_does_not_fall_back_to_default() -> TestResult {
    let sandbox = Sandbox::new()?;
    let default_dir = sandbox.home().join(".config/dustoff");
    fs::create_dir_all(&default_dir)?;
    fs::write(
        default_dir.join("config.toml"),
        sandbox
            .default_config_body()
            .replace("{root}", &sandbox.root().display().to_string()),
    )?;
    let output = Command::new(env!("CARGO_BIN_EXE_dustoff"))
        .env("HOME", sandbox.home())
        .env("XDG_CONFIG_HOME", sandbox.home().join(".config"))
        .args([
            "-c",
            &sandbox.root().join("missing.toml").display().to_string(),
            "run",
            "--dry-run",
        ])
        .output()?;
    assert_eq!(code(&output), 1);
    assert!(text(&output).1.contains("ERROR"));
    Ok(())
}

#[test]
fn run_without_dry_run_is_not_wired_and_changes_nothing() -> TestResult {
    let sandbox = Sandbox::new()?;
    sandbox.write_config(&sandbox.default_config_body())?;
    build_expired_projects(&sandbox)?;
    let before = snapshot(&sandbox.projects())?;
    let output = sandbox.dustoff(&["run"])?;
    assert_eq!(code(&output), 1);
    assert!(text(&output).1.contains("尚未接通"));
    assert_eq!(snapshot(&sandbox.projects())?, before);
    Ok(())
}

#[test]
fn unwired_subcommands_fail_without_side_effects() -> TestResult {
    let sandbox = Sandbox::new()?;
    sandbox.write_config(&sandbox.default_config_body())?;
    for args in [
        vec!["daemon", "--dry-run"],
        vec!["history"],
        vec!["init", "--force"],
    ] {
        let output = sandbox.dustoff(&args)?;
        assert_eq!(code(&output), 1, "{args:?}");
        assert!(text(&output).1.contains("尚未接通"), "{args:?}");
    }
    Ok(())
}

#[test]
fn help_and_version_exit_zero() -> TestResult {
    let sandbox = Sandbox::new()?;
    for args in [["--help"], ["--version"]] {
        let output = Command::new(env!("CARGO_BIN_EXE_dustoff"))
            .env("HOME", sandbox.home())
            .args(args)
            .output()?;
        assert_eq!(code(&output), 0, "{args:?}");
    }
    Ok(())
}

#[test]
fn missing_scan_root_is_a_local_failure_and_others_still_run() -> TestResult {
    let sandbox = Sandbox::new()?;
    build_expired_projects(&sandbox)?;
    let body = "scan_roots = [\"{root}/projects\", \"{root}/absent\"]\n[logging]\nlog_dir = \"{root}/logs\"\n";
    sandbox.write_config(body)?;
    let output = sandbox.dry_run()?;
    let (stdout, _) = text(&output);
    assert_eq!(code(&output), 2, "{stdout}");
    assert!(
        stdout.contains("demo-js/node_modules"),
        "独立根仍须处理: {stdout}"
    );
    assert!(stdout.contains("扫描根不存在"), "{stdout}");
    Ok(())
}

#[test]
fn custom_rules_match_exact_and_wildcard_with_authorization_rules() -> TestResult {
    let sandbox = Sandbox::new()?;
    let cm = sandbox.projects().join("cmake-app");
    fs::create_dir_all(cm.join("cmake-build-debug"))?;
    fs::create_dir_all(cm.join("cmake-build-release"))?;
    fs::write(cm.join("CMakeLists.txt"), "project(app)\n")?;
    fs::write(cm.join("cmake-build-debug/data.bin"), b"d")?;
    fs::write(cm.join("cmake-build-release/data.bin"), b"r")?;
    // 没有证据的 Node 闲置目录只能由精确规则授权。
    let node = sandbox.projects().join("node-app");
    fs::create_dir_all(node.join(".angular/cache"))?;
    fs::write(node.join("package.json"), "{}")?;
    fs::write(node.join(".angular/cache/x"), b"x")?;
    age_tree(&sandbox.projects(), 10)?;

    let body = String::from(
        "scan_roots = [\"{root}/projects\"]\n[logging]\nlog_dir = \"{root}/logs\"\n\n\
         [[custom_rules]]\nname = \"cmake-clion\"\nanchors = [\"CMakeLists.txt\"]\ntargets = [\"cmake-build-*\"]\n\n\
         [[custom_rules]]\nname = \"angular-exact\"\nanchors = [\"package.json\"]\ntargets = [\".angular\"]\n",
    );
    sandbox.write_config(&body)?;
    let output = sandbox.dry_run()?;
    let (stdout, _) = text(&output);
    assert_eq!(code(&output), 0, "{stdout}");
    assert!(stdout.contains("cmake-build-debug"), "{stdout}");
    assert!(stdout.contains("cmake-build-release"), "{stdout}");
    assert!(
        stdout.contains("angular-exact"),
        "精确规则应授权 .angular: {stdout}"
    );
    Ok(())
}

#[test]
fn closed_builtin_with_wildcard_only_match_is_not_authorized() -> TestResult {
    // .xwin-cache 是 Cargo 的 Closed 内置建议；*-cache 只是通配命中，不得授权。
    let sandbox = Sandbox::new()?;
    let rs = sandbox.projects().join("win-rs");
    fs::create_dir_all(rs.join(".xwin-cache/splat"))?;
    fs::write(rs.join("Cargo.toml"), "[package]\n")?;
    fs::write(rs.join(".xwin-cache/splat/x"), b"x")?;
    age_tree(&sandbox.projects(), 10)?;
    let body = String::from(
        "scan_roots = [\"{root}/projects\"]\n[logging]\nlog_dir = \"{root}/logs\"\n\n\
         [[custom_rules]]\nname = \"xwin-wild\"\nanchors = [\"Cargo.toml\"]\ntargets = [\"*-cache\"]\n",
    );
    sandbox.write_config(&body)?;
    let output = sandbox.dry_run()?;
    let (stdout, _) = text(&output);
    assert_eq!(code(&output), 0, "{stdout}");
    assert!(
        candidate_row(&stdout, ".xwin-cache").is_none(),
        "仅通配命中不得授权 Closed 内置: {stdout}"
    );
    assert!(stdout.contains("需精确名称授权"), "{stdout}");
    Ok(())
}

#[test]
fn unlicensed_node_modules_without_evidence_is_reported_not_deleted() -> TestResult {
    let sandbox = Sandbox::new()?;
    let js = sandbox.projects().join("bare-js");
    fs::create_dir_all(js.join("node_modules/x"))?;
    fs::write(js.join("package.json"), "{}")?;
    age_tree(&sandbox.projects(), 10)?;
    sandbox.write_config(&sandbox.default_config_body())?;
    let output = sandbox.dry_run()?;
    let (stdout, _) = text(&output);
    assert_eq!(code(&output), 0);
    assert!(
        candidate_row(&stdout, "bare-js/node_modules").is_none(),
        "无证据不得列为可清理: {stdout}"
    );
    assert!(stdout.contains("[未许可]"), "{stdout}");
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn symlink_inside_candidate_is_not_followed() -> TestResult {
    let sandbox = Sandbox::new()?;
    sandbox.write_config(&sandbox.default_config_body())?;
    build_expired_projects(&sandbox)?;
    let sentinel = sandbox.root().join("sentinel");
    fs::create_dir_all(&sentinel)?;
    fs::write(sentinel.join("keep.txt"), b"keep")?;
    std::os::unix::fs::symlink(
        &sentinel,
        sandbox.projects().join("demo-rs/target/debug/link"),
    )?;
    age_tree(&sandbox.projects(), 10)?;
    let before = snapshot(&sentinel)?;

    let output = sandbox.dry_run()?;
    assert_eq!(code(&output), 0, "{}", text(&output).0);
    assert_eq!(snapshot(&sentinel)?, before, "哨兵目录不得被访问或修改");
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn candidate_that_is_a_symlink_is_never_entered() -> TestResult {
    let sandbox = Sandbox::new()?;
    sandbox.write_config(&sandbox.default_config_body())?;
    let sentinel = sandbox.root().join("sentinel");
    fs::create_dir_all(sentinel.join("target/debug"))?;
    fs::write(sentinel.join("target/debug/keep"), b"keep")?;
    let project = sandbox.projects().join("linked");
    fs::create_dir_all(&project)?;
    fs::write(project.join("Cargo.toml"), "[package]\n")?;
    std::os::unix::fs::symlink(sentinel.join("target"), project.join("target"))?;
    age_tree(&sandbox.root().join("sentinel"), 10)?;
    let before = snapshot(&sentinel)?;

    let output = sandbox.dry_run()?;
    let (stdout, _) = text(&output);
    assert_eq!(code(&output), 0, "{stdout}");
    assert!(
        candidate_row(&stdout, "linked/target").is_none(),
        "{stdout}"
    );
    assert_eq!(snapshot(&sentinel)?, before);
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn hard_link_inside_candidate_is_counted_once() -> TestResult {
    let sandbox = Sandbox::new()?;
    sandbox.write_config(&sandbox.default_config_body())?;
    let project = sandbox.projects().join("linked-rs");
    fs::create_dir_all(project.join("target/debug"))?;
    fs::write(project.join("Cargo.toml"), "[package]\n")?;
    fs::create_dir_all(project.join("target/debug/deps"))?;
    File::create(project.join("target/debug/.cargo-lock"))?;
    fs::write(project.join("target/debug/a.bin"), vec![7u8; 4096])?;
    fs::hard_link(
        project.join("target/debug/a.bin"),
        project.join("target/debug/b.bin"),
    )?;
    age_tree(&sandbox.projects(), 10)?;

    let output = sandbox.dry_run()?;
    let (stdout, _) = text(&output);
    assert_eq!(code(&output), 0, "{stdout}");
    assert!(
        stdout.contains("4.00 KiB"),
        "同一对象两个名称只计一次: {stdout}"
    );
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn run_files_inside_candidate_are_preserved_and_candidate_is_partial() -> TestResult {
    // 日志目录位于候选 target 内：第一轮生成日志，老化整棵树后第二轮应为选择性清理。
    let sandbox = Sandbox::new()?;
    let project = sandbox.projects().join("log-in-target");
    fs::create_dir_all(project.join("target/debug/deps"))?;
    fs::write(project.join("Cargo.toml"), "[package]\n")?;
    File::create(project.join("target/debug/.cargo-lock"))?;
    fs::write(project.join("target/debug/old.bin"), vec![1u8; 2048])?;
    let body = "scan_roots = [\"{root}/projects\"]\n[logging]\nlog_dir = \"{root}/projects/log-in-target/target/logs\"\n"
        .replace("{root}", &sandbox.root().display().to_string());
    sandbox.write_config(&body)?;
    let first = sandbox.dry_run()?;
    assert_eq!(code(&first), 0, "{}", text(&first).0);
    age_tree(&sandbox.projects(), 10)?;

    let output = sandbox.dry_run()?;
    let (stdout, _) = text(&output);
    assert_eq!(code(&output), 0, "{stdout}");
    let row = candidate_row(&stdout, "log-in-target/target").unwrap_or_default();
    assert!(
        row.starts_with("选择性清理"),
        "运行文件所在候选应为选择性清理: {stdout}"
    );
    assert!(stdout.contains("[运行文件保护]"), "{stdout}");
    assert!(
        project.join("target/logs/dustoff.log").exists(),
        "运行文件必须保留"
    );
    Ok(())
}

/// 候选表中的全部状态行（已排序），用于比较两次运行的结果是否一致。
fn status_rows(stdout: &str) -> Vec<String> {
    const STATUS: [&str; 4] = ["可清理", "选择性清理", "跳过(", "故障"];
    let mut rows: Vec<String> = stdout
        .lines()
        .filter(|line| STATUS.iter().any(|status| line.starts_with(status)))
        .map(str::to_owned)
        .collect();
    rows.sort();
    rows
}

#[test]
fn nested_projects_are_both_discovered() -> TestResult {
    let sandbox = Sandbox::new()?;
    sandbox.write_config(&sandbox.default_config_body())?;
    let outer = sandbox.projects().join("outer");
    fs::create_dir_all(outer.join("node_modules"))?;
    fs::write(outer.join("package.json"), "{}")?;
    fs::write(
        outer.join("node_modules/.package-lock.json"),
        "{\"lockfileVersion\":3,\"packages\":{}}",
    )?;
    let inner = outer.join("services/api");
    fs::create_dir_all(inner.join("target/debug/deps"))?;
    fs::write(inner.join("Cargo.toml"), "[package]\n")?;
    File::create(inner.join("target/debug/.cargo-lock"))?;
    age_tree(&sandbox.projects(), 10)?;

    let output = sandbox.dry_run()?;
    let (stdout, _) = text(&output);
    assert_eq!(code(&output), 0, "{stdout}");
    assert!(
        candidate_row(&stdout, "outer/node_modules").is_some(),
        "{stdout}"
    );
    assert!(
        candidate_row(&stdout, "services/api/target").is_some(),
        "嵌套子项目须被发现: {stdout}"
    );
    Ok(())
}

#[test]
fn scan_root_order_does_not_change_the_result() -> TestResult {
    let sandbox = Sandbox::new()?;
    build_expired_projects(&sandbox)?;
    let a = sandbox.projects().join("demo-rs").display().to_string();
    let b = sandbox.projects().join("demo-js").display().to_string();
    let root_ab =
        format!("scan_roots = [\"{a}\", \"{b}\"]\n[logging]\nlog_dir = \"{{root}}/logs\"\n");
    let root_ba =
        format!("scan_roots = [\"{b}\", \"{a}\"]\n[logging]\nlog_dir = \"{{root}}/logs\"\n");

    sandbox.write_config(&root_ab)?;
    let first = sandbox.dry_run()?;
    sandbox.write_config(&root_ba)?;
    let second = sandbox.dry_run()?;
    assert_eq!(code(&first), 0, "{}", text(&first).0);
    assert_eq!(code(&second), 0, "{}", text(&second).0);
    assert_eq!(status_rows(&text(&first).0), status_rows(&text(&second).0));
    assert_eq!(status_rows(&text(&first).0).len(), 2);
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn non_utf8_artifact_path_is_a_local_failure_and_is_not_deleted_or_listed_as_ok() -> TestResult {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let sandbox = Sandbox::new()?;
    sandbox.write_config(&sandbox.default_config_body())?;
    let bad = sandbox.projects().join(OsStr::from_bytes(b"bad-\xff"));
    fs::create_dir_all(bad.join("target/debug/deps"))?;
    fs::write(bad.join("Cargo.toml"), "[package]\n")?;
    File::create(bad.join("target/debug/.cargo-lock"))?;
    fs::write(bad.join("target/debug/deps/lib.rlib"), b"x")?;
    age_tree(&sandbox.projects(), 10)?;

    let output = sandbox.dry_run()?;
    let (stdout, _) = text(&output);
    assert_eq!(code(&output), 2, "{stdout}");
    assert!(stdout.contains("审计路径无法无损表示"), "{stdout}");
    assert!(
        status_rows(&stdout)
            .iter()
            .all(|row| !row.starts_with("可清理")),
        "{stdout}"
    );
    assert!(bad.join("target/debug/deps/lib.rlib").exists());
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn instance_lock_permission_denied_is_overall_failure_not_contention() -> TestResult {
    use std::os::unix::fs::PermissionsExt;
    let sandbox = Sandbox::new()?;
    sandbox.write_config(&sandbox.default_config_body())?;
    build_expired_projects(&sandbox)?;
    let data_dir = sandbox.home().join(".local/share/dustoff");
    fs::create_dir_all(&data_dir)?;
    fs::set_permissions(&data_dir, fs::Permissions::from_mode(0o500))?;
    let output = sandbox.dry_run();
    // 恢复权限，保证临时目录可以被清理。
    fs::set_permissions(&data_dir, fs::Permissions::from_mode(0o700))?;
    let output = output?;
    let (stdout, stderr) = text(&output);
    assert_eq!(code(&output), 1, "{stdout}{stderr}");
    assert!(stderr.contains("ERROR"), "{stderr}");
    assert!(
        !stderr.contains("WARN"),
        "权限拒绝不得误报为正常竞争: {stderr}"
    );
    Ok(())
}
