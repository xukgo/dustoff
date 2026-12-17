#![cfg(target_os = "linux")]
//! 独立代码审查（BLOCK）的正式回归测试。编号对应修复台账 R01～R10 与对照场景 01～20。
//!
//! 所有文件系统状态位于 TempDir 沙箱。挂载相关用例通过 `unshare -Urm` 在私有挂载命名空间中
//! 执行，不修改宿主挂载表。

mod common;
use common::*;

use std::fs::{self, File};
use std::io::Write;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::{Command, Output};
use std::time::SystemTime;

/// 以指定配置文件运行 `run --dry-run`。
fn dry_run_with(sandbox: &Sandbox, config: &Path) -> std::io::Result<Output> {
    Command::new(env!("CARGO_BIN_EXE_dustoff"))
        .env("HOME", sandbox.home())
        .env("XDG_CONFIG_HOME", sandbox.home().join(".config"))
        .arg("-c")
        .arg(config)
        .args(["run", "--dry-run"])
        .current_dir(sandbox.root())
        .output()
}

/// 在私有挂载命名空间中把 `src` 绑定挂载到 `dst`，然后运行 dustoff。
fn dry_run_with_bind_mount(
    sandbox: &Sandbox,
    config: &Path,
    src: &Path,
    dst: &Path,
) -> std::io::Result<Output> {
    Command::new("unshare")
        .args([
            "-Urm",
            "sh",
            "-c",
            "mount --bind \"$1\" \"$2\" && shift 2 && exec \"$@\"",
            "sh",
        ])
        .arg(src)
        .arg(dst)
        .arg(env!("CARGO_BIN_EXE_dustoff"))
        .arg("-c")
        .arg(config)
        .args(["run", "--dry-run"])
        .env("HOME", sandbox.home())
        .env("XDG_CONFIG_HOME", sandbox.home().join(".config"))
        .current_dir(sandbox.root())
        .output()
}

fn write_config_at(path: &Path, body: &str) -> std::io::Result<()> {
    fs::write(path, body)
}

/// 日志目录中放置一个超过单文件上限（1 MiB）的活动日志，使首次写入必然触发轮转。
fn oversized_active_log(log_dir: &Path) -> std::io::Result<()> {
    fs::create_dir_all(log_dir)?;
    let mut file = File::create(log_dir.join("dustoff.log"))?;
    let line = vec![b'a'; 1023];
    for _ in 0..1100 {
        file.write_all(&line)?;
        file.write_all(b"\n")?;
    }
    Ok(())
}

fn log_config_body(scan_root: &Path, log_dir: &Path) -> String {
    format!(
        "scan_roots = [\"{}\"]\n[logging]\nlog_dir = \"{}\"\n",
        scan_root.display(),
        log_dir.display()
    )
}

/// 把符号链接本身的 mtime（不跟随）设为 `days` 天前。`age_tree` 不处理链接本身。
fn age_link(path: &Path, days: u64) -> std::io::Result<()> {
    use rustix::fs::{AtFlags, CWD, Timespec, Timestamps, utimensat};
    let secs = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_err(std::io::Error::other)?
        .as_secs()
        .saturating_sub(days * 86_400);
    let when = Timespec {
        tv_sec: i64::try_from(secs).map_err(std::io::Error::other)?,
        tv_nsec: 0,
    };
    let times = Timestamps {
        last_access: when,
        last_modification: when,
    };
    utimensat(CWD, path, &times, AtFlags::SYMLINK_NOFOLLOW).map_err(std::io::Error::from)
}

/// 日志轮转用例使用的配置：单文件上限 1 MiB，使预置的活动日志必然超限。
fn rotating_body(sandbox: &Sandbox) -> String {
    format!(
        "scan_roots = [\"{}\"]\ndefault_idle_time = \"72h\"\n[logging]\nlog_dir = \"{}\"\nmax_log_size_mb = 1\n",
        sandbox.projects().display(),
        sandbox.log_dir().display()
    )
}

fn expired_tree(root: &Path) -> std::io::Result<()> {
    age_tree(root, 10)
}

// ---------------------------------------------------------------------------
// R01 日志轮转不得误删、覆盖或移动用户文件
// ---------------------------------------------------------------------------

#[test]
fn r01_config_named_like_rotated_log_is_never_renamed() -> TestResult {
    // 场景 16：配置文件本身位于日志目录并命名为 dustoff.log.1。
    let sandbox = Sandbox::new()?;
    let logs = sandbox.log_dir();
    oversized_active_log(&logs)?;
    let config = logs.join("dustoff.log.1");
    write_config_at(
        &config,
        &log_config_body(&sandbox.projects(), &logs)
            .replace("log_dir = ", "max_log_size_mb = 1\nlog_dir = "),
    )?;
    let before = fs::read(&config)?;

    // 配置文件不得位于日志目录并使用运行日志文件名：整份配置拒绝，文件原样保留。
    let output = dry_run_with(&sandbox, &config)?;
    let (_, stderr) = text(&output);
    assert_eq!(code(&output), 1, "{stderr}");
    assert!(stderr.contains("配置文件不得位于运行日志目录"), "{stderr}");
    assert_eq!(fs::read(&config)?, before, "配置文件不得被轮转移动或覆盖");
    Ok(())
}

#[test]
fn r01_unrelated_file_named_dustoff_log_1_is_kept() -> TestResult {
    // 场景 17：日志目录中存在用户无关文件 dustoff.log.1。
    let sandbox = Sandbox::new()?;
    sandbox.write_config(&rotating_body(&sandbox))?;
    let logs = sandbox.log_dir();
    oversized_active_log(&logs)?;
    fs::write(logs.join("dustoff.log.1"), b"user data")?;

    let output = sandbox.dry_run()?;
    assert_eq!(code(&output), 0, "{}", text(&output).0);
    assert_eq!(
        fs::read(logs.join("dustoff.log.1"))?,
        b"user data",
        "用户文件不得被改名或删除"
    );
    Ok(())
}

#[test]
fn r01_out_of_retention_user_file_is_never_deleted() -> TestResult {
    // 场景 18：超出保留编号的无关文件。
    let sandbox = Sandbox::new()?;
    sandbox.write_config(&rotating_body(&sandbox))?;
    let logs = sandbox.log_dir();
    oversized_active_log(&logs)?;
    fs::write(logs.join("dustoff.log.99"), b"keep me")?;

    let output = sandbox.dry_run()?;
    assert_eq!(code(&output), 0, "{}", text(&output).0);
    assert_eq!(
        fs::read(logs.join("dustoff.log.99"))?,
        b"keep me",
        "超出保留数量的无关文件也不得删除"
    );
    Ok(())
}

#[test]
fn r01_rotation_target_with_second_hard_link_keeps_both_names() -> TestResult {
    // 场景 19：轮转目标具有多个硬链接，另一名称位于日志目录外的用户目录。
    let sandbox = Sandbox::new()?;
    sandbox.write_config(&rotating_body(&sandbox))?;
    let logs = sandbox.log_dir();
    oversized_active_log(&logs)?;
    let outside = sandbox.root().join("user-keep.txt");
    fs::write(&outside, b"shared")?;
    fs::hard_link(&outside, logs.join("dustoff.log.1"))?;

    let output = sandbox.dry_run()?;
    assert_eq!(code(&output), 0, "{}", text(&output).0);
    assert_eq!(
        fs::read(logs.join("dustoff.log.1"))?,
        b"shared",
        "多硬链接的轮转目标不得被移动"
    );
    assert_eq!(fs::read(&outside)?, b"shared");
    Ok(())
}

#[test]
fn r01_history_alias_to_rotated_log_is_never_modified() -> TestResult {
    // 场景 20：历史文件通过祖先目录别名与轮转文件指向同一对象。
    let sandbox = Sandbox::new()?;
    let logs = sandbox.log_dir();
    oversized_active_log(&logs)?;
    fs::write(logs.join("dustoff.log.1"), b"history record\n")?;
    symlink(&logs, sandbox.root().join("alias"))?;
    let config = sandbox.root().join("conf/alias-history.toml");
    let body = format!(
        "scan_roots = [\"{}\"]\n[logging]\nlog_dir = \"{}\"\nmax_log_size_mb = 1\nhistory_file = \"{}\"\n",
        sandbox.projects().display(),
        logs.display(),
        sandbox.root().join("alias/dustoff.log.1").display()
    );
    write_config_at(&config, &body)?;

    let output = dry_run_with(&sandbox, &config)?;
    // 历史路径经别名与轮转文件重合：须在副作用之前以运行文件冲突拒绝（修复 L-02），文件内容不变。
    assert_eq!(code(&output), 1, "{}", text(&output).0);
    assert!(
        text(&output).1.contains("运行文件路径冲突"),
        "{}",
        text(&output).1
    );
    assert_eq!(
        fs::read(logs.join("dustoff.log.1"))?,
        b"history record\n",
        "历史文件内容不得被轮转改动"
    );
    Ok(())
}

#[test]
fn r01_active_log_hard_linked_to_history_is_never_appended() -> TestResult {
    // 活动日志与历史文件为同一对象：预演不得向历史文件追加日志行。
    let sandbox = Sandbox::new()?;
    let logs = sandbox.log_dir();
    fs::create_dir_all(&logs)?;
    fs::write(logs.join("dustoff.log"), b"{\"history\":1}\n")?;
    fs::hard_link(logs.join("dustoff.log"), logs.join("history.jsonl"))?;
    let body = format!(
        "scan_roots = [\"{}\"]\n[logging]\nlog_dir = \"{}\"\nmax_log_size_mb = 1\nhistory_file = \"{}\"\n",
        sandbox.projects().display(),
        logs.display(),
        logs.join("history.jsonl").display()
    );
    let config = sandbox.root().join("conf/shared.toml");
    write_config_at(&config, &body)?;
    let before = fs::read(logs.join("history.jsonl"))?;

    let output = dry_run_with(&sandbox, &config)?;
    // 活动日志与历史文件为同一对象：须在副作用之前以运行文件冲突拒绝（修复 L-02），历史内容不变。
    assert_eq!(code(&output), 1, "{}", text(&output).0);
    assert!(
        text(&output).1.contains("运行文件路径冲突"),
        "{}",
        text(&output).1
    );
    assert_eq!(
        fs::read(logs.join("history.jsonl"))?,
        before,
        "历史文件不得被日志追加"
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// R02 版本控制元数据目录不得成为候选
// ---------------------------------------------------------------------------

#[test]
fn r02_vcs_metadata_directories_are_never_candidates() -> TestResult {
    for name in [".git", ".hg", ".svn"] {
        let sandbox = Sandbox::new()?;
        let project = sandbox.projects().join("vcs");
        fs::create_dir_all(project.join(name).join("objects"))?;
        fs::write(project.join("Cargo.toml"), "[package]\n")?;
        fs::write(project.join(name).join("objects/pack"), b"history")?;
        expired_tree(&sandbox.projects())?;
        let body = format!(
            "scan_roots = [\"{}\"]\n[logging]\nlog_dir = \"{}\"\n\n[[custom_rules]]\nname = \"custom\"\nanchors = [\"Cargo.toml\"]\ntargets = [\"{name}\"]\n",
            sandbox.projects().display(),
            sandbox.log_dir().display()
        );
        sandbox.write_config(&body)?;
        let output = sandbox.dry_run()?;
        let (stdout, _) = text(&output);
        assert!(
            candidate_row(&stdout, &format!("vcs/{name}")).is_none(),
            "{name} 不得成为候选: {stdout}"
        );
        assert!(
            project.join(name).join("objects/pack").exists(),
            "{name} 内容必须保留"
        );
        assert_ne!(code(&output), 2, "{stdout}");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// R03 自定义 ignore_marker 不得替换默认 .noclean
// ---------------------------------------------------------------------------

#[test]
fn r03_default_noclean_still_protects_when_custom_marker_is_set() -> TestResult {
    let sandbox = Sandbox::new()?;
    build_expired_projects(&sandbox)?;
    fs::write(sandbox.projects().join("demo-js/.noclean"), b"")?;
    let body = format!(
        "scan_roots = [\"{}\"]\nignore_marker = \".keep\"\n[logging]\nlog_dir = \"{}\"\n",
        sandbox.projects().display(),
        sandbox.log_dir().display()
    );
    sandbox.write_config(&body)?;
    let output = sandbox.dry_run()?;
    let (stdout, _) = text(&output);
    assert_eq!(code(&output), 0, "{stdout}");
    assert!(
        candidate_row(&stdout, "demo-js/node_modules").is_none_or(|row| !row.starts_with("可清理")),
        "默认 .noclean 必须始终有效: {stdout}"
    );
    Ok(())
}

#[test]
fn r03_custom_marker_protects_deep_candidate_content_too() -> TestResult {
    let sandbox = Sandbox::new()?;
    build_expired_projects(&sandbox)?;
    fs::write(sandbox.projects().join("demo-rs/target/debug/.keep"), b"")?;
    let body = format!(
        "scan_roots = [\"{}\"]\nignore_marker = \".keep\"\n[logging]\nlog_dir = \"{}\"\n",
        sandbox.projects().display(),
        sandbox.log_dir().display()
    );
    sandbox.write_config(&body)?;
    let output = sandbox.dry_run()?;
    let (stdout, _) = text(&output);
    let row = candidate_row(&stdout, "demo-rs/target").unwrap_or_default();
    assert!(
        row.starts_with("跳过(豁免标记)"),
        "自定义标记须在候选内部生效: {stdout}"
    );
    Ok(())
}

#[test]
fn r03_both_markers_present_behaves_as_one_protection() -> TestResult {
    let sandbox = Sandbox::new()?;
    build_expired_projects(&sandbox)?;
    fs::write(sandbox.projects().join("demo-js/.noclean"), b"")?;
    fs::write(sandbox.projects().join("demo-js/.keep"), b"")?;
    let body = format!(
        "scan_roots = [\"{}\"]\nignore_marker = \".keep\"\n[logging]\nlog_dir = \"{}\"\n",
        sandbox.projects().display(),
        sandbox.log_dir().display()
    );
    sandbox.write_config(&body)?;
    let output = sandbox.dry_run()?;
    let (stdout, _) = text(&output);
    assert_eq!(code(&output), 0, "{stdout}");
    assert!(
        candidate_row(&stdout, "demo-js/node_modules").is_none_or(|row| !row.starts_with("可清理")),
        "{stdout}"
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// R04 身份证据不得经由链接取得
// ---------------------------------------------------------------------------

#[test]
fn r04_cargo_evidence_through_symlinked_profile_is_refused() -> TestResult {
    // 场景 11：取证目录 target/debug 为指向外部目录的符号链接。
    let sandbox = Sandbox::new()?;
    sandbox.write_config(&sandbox.default_config_body())?;
    let project = sandbox.projects().join("linked-cargo");
    fs::create_dir_all(project.join("target"))?;
    fs::write(project.join("Cargo.toml"), "[package]\n")?;
    let external = sandbox.root().join("external-profile");
    fs::create_dir_all(external.join("deps"))?;
    File::create(external.join(".cargo-lock"))?;
    symlink(&external, project.join("target/debug"))?;
    fs::write(project.join("target/keep.bin"), b"x")?;
    expired_tree(&sandbox.projects())?;
    age_link(&project.join("target/debug"), 10)?;
    let before = snapshot(&external)?;

    let output = sandbox.dry_run()?;
    let (stdout, _) = text(&output);
    let row = candidate_row(&stdout, "linked-cargo/target").unwrap_or_default();
    assert!(
        !row.starts_with("可清理") && !row.starts_with("选择性清理"),
        "外部证据不得授权 target: {stdout}"
    );
    assert_eq!(snapshot(&external)?, before, "外部目录不得被访问或修改");
    Ok(())
}

#[test]
fn r04_node_evidence_as_symlink_is_not_evidence() -> TestResult {
    let sandbox = Sandbox::new()?;
    let js = sandbox.projects().join("node-link");
    fs::create_dir_all(js.join("node_modules"))?;
    fs::write(js.join("package.json"), "{}")?;
    let external = sandbox.root().join("ext.json");
    fs::write(&external, "{\"lockfileVersion\":3,\"packages\":{}}")?;
    symlink(&external, js.join("node_modules/.package-lock.json"))?;
    expired_tree(&sandbox.projects())?;
    age_link(&js.join("node_modules/.package-lock.json"), 10)?;
    sandbox.write_config(&sandbox.default_config_body())?;
    let output = sandbox.dry_run()?;
    let (stdout, _) = text(&output);
    assert!(
        candidate_row(&stdout, "node-link/node_modules")
            .is_none_or(|row| !row.starts_with("可清理")),
        "{stdout}"
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// R05 构建锁为链接时不得绕过保护
// ---------------------------------------------------------------------------

#[test]
fn r05_build_lock_symlink_is_a_local_failure_not_a_free_lock() -> TestResult {
    // 场景 12：构建锁本身为符号链接，指向外部未占用文件。
    let sandbox = Sandbox::new()?;
    sandbox.write_config(&sandbox.default_config_body())?;
    build_expired_projects(&sandbox)?;
    let target_debug = sandbox.projects().join("demo-rs/target/debug");
    let ext_dir = sandbox.root().join("ext");
    fs::create_dir_all(&ext_dir)?;
    let external = ext_dir.join("external.lock");
    fs::write(&external, b"")?;
    fs::remove_file(target_debug.join(".cargo-lock"))?;
    symlink(&external, target_debug.join(".cargo-lock"))?;
    expired_tree(&sandbox.projects())?;
    age_link(&target_debug.join(".cargo-lock"), 10)?;
    let before = snapshot(&ext_dir)?;

    let output = sandbox.dry_run()?;
    let (stdout, _) = text(&output);
    assert_eq!(code(&output), 2, "无法核验的构建锁必须是局部故障: {stdout}");
    let row = candidate_row(&stdout, "demo-rs/target").unwrap_or_default();
    assert!(
        !row.starts_with("可清理") && !row.starts_with("选择性"),
        "{stdout}"
    );
    assert_eq!(snapshot(&ext_dir)?, before, "外部锁目标不得被访问或修改");
    Ok(())
}

#[test]
fn r05_build_lock_directory_is_a_local_failure() -> TestResult {
    let sandbox = Sandbox::new()?;
    sandbox.write_config(&sandbox.default_config_body())?;
    build_expired_projects(&sandbox)?;
    let target_debug = sandbox.projects().join("demo-rs/target/debug");
    // 保留证据文件 .cargo-lock，另放置同名的构建锁目录 .cargo-build-lock。
    fs::create_dir_all(target_debug.join(".cargo-build-lock"))?;
    expired_tree(&sandbox.projects())?;
    let output = sandbox.dry_run()?;
    assert_eq!(code(&output), 2, "{}", text(&output).0);
    Ok(())
}

// ---------------------------------------------------------------------------
// R06a 扫描根本身不得被其他候选授权删除
// ---------------------------------------------------------------------------

#[test]
fn r06a_scan_root_that_is_also_a_candidate_is_protected_in_both_orders() -> TestResult {
    // 场景 13：候选 target 同时是另一扫描根。
    let sandbox = Sandbox::new()?;
    build_expired_projects(&sandbox)?;
    let project = sandbox.projects().join("demo-rs");
    let target = project.join("target");
    let rows = [
        format!(
            "scan_roots = [\"{}\", \"{}\"]\n[logging]\nlog_dir = \"{}\"\n",
            project.display(),
            target.display(),
            sandbox.log_dir().display()
        ),
        format!(
            "scan_roots = [\"{}\", \"{}\"]\n[logging]\nlog_dir = \"{}\"\n",
            target.display(),
            project.display(),
            sandbox.log_dir().display()
        ),
    ];
    for body in rows {
        sandbox.write_config(&body)?;
        let output = sandbox.dry_run()?;
        let (stdout, _) = text(&output);
        let row = candidate_row(&stdout, "demo-rs/target").unwrap_or_default();
        assert!(
            !row.starts_with("可清理"),
            "扫描根本身不得作为候选被清理: {stdout}"
        );
        assert!(
            target.join("debug/deps/lib.rlib").exists(),
            "扫描根内容必须保留"
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// R06b 祖先链接与别名不得绕过全局排除或主目录保护
// ---------------------------------------------------------------------------

#[test]
fn r06b_excluded_project_reached_through_ancestor_alias_stays_excluded() -> TestResult {
    // 场景 14：真实目录被排除，另一扫描根经过中间符号链接指向同一目录。
    let sandbox = Sandbox::new()?;
    let real = sandbox.root().join("real");
    fs::create_dir_all(real.join("proj/node_modules/x"))?;
    fs::write(real.join("proj/package.json"), "{}")?;
    fs::write(
        real.join("proj/node_modules/.package-lock.json"),
        "{\"lockfileVersion\":3,\"packages\":{}}",
    )?;
    symlink(&real, sandbox.root().join("alias"))?;
    expired_tree(&real)?;
    let body = format!(
        "scan_roots = [\"{}\"]\nexclude_paths = [\"{}\"]\n[logging]\nlog_dir = \"{}\"\n",
        sandbox.root().join("alias/proj").display(),
        real.join("proj").display(),
        sandbox.log_dir().display()
    );
    sandbox.write_config(&body)?;
    let output = sandbox.dry_run()?;
    let (stdout, _) = text(&output);
    assert!(
        candidate_row(&stdout, "proj/node_modules").is_none(),
        "排除目录不得经别名被发现: {stdout}"
    );
    Ok(())
}

#[test]
fn r06b_home_reached_through_alias_is_refused() -> TestResult {
    // 禁止为核验等价性跟随链接（api-contract 扫描根准入）：经别名到达主目录的根不被解析，
    // 而是作为位置无法核实的入口被隔离（局部故障，退出码 2），主目录不被扫描、不产生候选。
    let sandbox = Sandbox::new()?;
    symlink(sandbox.home(), sandbox.root().join("home-alias"))?;
    let body = format!(
        "scan_roots = [\"{}\"]\n[logging]\nlog_dir = \"{}\"\n",
        sandbox.root().join("home-alias").display(),
        sandbox.log_dir().display()
    );
    sandbox.write_config(&body)?;
    let output = sandbox.dry_run()?;
    let (stdout, stderr) = text(&output);
    assert_eq!(code(&output), 2, "{stdout}{stderr}");
    assert!(stdout.contains("符号链接"), "{stdout}");
    assert!(stdout.contains("可清理 0 个"), "{stdout}");
    Ok(())
}

#[test]
fn r06b_scan_root_that_is_itself_a_symlink_is_not_walked() -> TestResult {
    let sandbox = Sandbox::new()?;
    build_expired_projects(&sandbox)?;
    symlink(sandbox.projects(), sandbox.root().join("proj-link"))?;
    let body = format!(
        "scan_roots = [\"{}\"]\n[logging]\nlog_dir = \"{}\"\n",
        sandbox.root().join("proj-link").display(),
        sandbox.log_dir().display()
    );
    sandbox.write_config(&body)?;
    let output = sandbox.dry_run()?;
    let (stdout, _) = text(&output);
    assert_eq!(code(&output), 2, "{stdout}");
    assert!(
        candidate_row(&stdout, "demo-js/node_modules").is_none(),
        "{stdout}"
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// R06c 挂载点与嵌套扫描根
// ---------------------------------------------------------------------------

#[test]
fn r06c_custom_mount_point_candidate_is_a_mount_boundary() -> TestResult {
    let sandbox = Sandbox::new()?;
    let project = sandbox.projects().join("mnt-proj");
    fs::create_dir_all(project.join("cache-mnt"))?;
    fs::write(project.join("Cargo.toml"), "[package]\n")?;
    let other = sandbox.root().join("other-disk");
    fs::create_dir_all(other.join("inner"))?;
    fs::write(other.join("inner/data.bin"), b"data")?;
    expired_tree(&sandbox.projects())?;
    expired_tree(&other)?;
    let body = format!(
        "scan_roots = [\"{}\"]\n[logging]\nlog_dir = \"{}\"\n\n[[custom_rules]]\nname = \"cache\"\nanchors = [\"Cargo.toml\"]\ntargets = [\"cache-*\"]\n",
        sandbox.projects().display(),
        sandbox.log_dir().display()
    );
    let config = sandbox.root().join("conf/mount.toml");
    write_config_at(&config, &body)?;
    let output = dry_run_with_bind_mount(&sandbox, &config, &other, &project.join("cache-mnt"))?;
    let (stdout, stderr) = text(&output);
    assert!(
        candidate_row(&stdout, "cache-mnt").is_none(),
        "挂载点不得作为候选: {stdout}{stderr}"
    );
    assert_eq!(code(&output), 0, "{stdout}{stderr}");
    Ok(())
}

#[test]
fn r06c_nested_scan_root_inside_candidate_keeps_parent_selective() -> TestResult {
    // 场景 13 的相邻契约：候选内含另一扫描根时父候选选择性保留，子根独立评估。
    let sandbox = Sandbox::new()?;
    let parent = sandbox.projects().join("parent");
    let child = parent.join("out/nested");
    fs::create_dir_all(child.join("target/debug/deps"))?;
    fs::write(child.join("Cargo.toml"), "[package]\n")?;
    File::create(child.join("target/debug/.cargo-lock"))?;
    fs::write(child.join("target/debug/deps/x.rlib"), b"x")?;
    fs::write(parent.join("Cargo.toml"), "[package]\n")?;
    fs::create_dir_all(parent.join("out"))?;
    fs::write(parent.join("out/loose.bin"), b"loose")?;
    expired_tree(&sandbox.projects())?;
    let body = format!(
        "scan_roots = [\"{}\", \"{}\"]\n[logging]\nlog_dir = \"{}\"\n\n[[custom_rules]]\nname = \"out\"\nanchors = [\"Cargo.toml\"]\ntargets = [\"out\"]\n",
        parent.display(),
        child.display(),
        sandbox.log_dir().display()
    );
    sandbox.write_config(&body)?;
    let output = sandbox.dry_run()?;
    let (stdout, _) = text(&output);
    assert_eq!(code(&output), 0, "{stdout}");
    let parent_row = candidate_row(&stdout, "parent/out").unwrap_or_default();
    assert!(
        parent_row.starts_with("选择性清理"),
        "父候选须保留子扫描根: {stdout}"
    );
    assert!(
        candidate_row(&stdout, "nested/target").is_some_and(|row| row.starts_with("可清理")),
        "{stdout}"
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// R08 日志配置溢出
// ---------------------------------------------------------------------------

#[test]
fn r08_log_size_overflow_is_a_config_error_not_a_panic() -> TestResult {
    for value in ["18446744073709551615", "17592186044416"] {
        let sandbox = Sandbox::new()?;
        let body = format!(
            "scan_roots = [\"{}\"]\n[logging]\nlog_dir = \"{}\"\nmax_log_size_mb = {value}\n",
            sandbox.projects().display(),
            sandbox.log_dir().display()
        );
        sandbox.write_config(&body)?;
        let output = sandbox.dry_run()?;
        let (_, stderr) = text(&output);
        assert_eq!(code(&output), 1, "溢出必须是配置错误: {stderr}");
        assert!(stderr.contains("max_log_size_mb"), "{stderr}");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// R10 输出转义：路径中的控制字符不得伪造报告行
// ---------------------------------------------------------------------------

#[test]
fn r10_control_characters_in_paths_cannot_forge_report_rows() -> TestResult {
    use std::ffi::OsStr;
    let sandbox = Sandbox::new()?;
    sandbox.write_config(&sandbox.default_config_body())?;
    let name = OsStr::new("evil\n可清理 fake /x");
    let project = sandbox.projects().join(name);
    fs::create_dir_all(project.join("node_modules/x"))?;
    fs::write(project.join("package.json"), "{}")?;
    fs::write(
        project.join("node_modules/.package-lock.json"),
        "{\"lockfileVersion\":3,\"packages\":{}}",
    )?;
    expired_tree(&sandbox.projects())?;
    let output = sandbox.dry_run()?;
    let (stdout, _) = text(&output);
    // 原始换行不得把路径切成独立行：不存在以伪造片段开头的行，且路径以转义形式出现在同一行。
    assert!(
        !stdout
            .lines()
            .any(|line| line.starts_with("fake /x") || line.starts_with(" fake")),
        "控制字符不得产生伪造行: {stdout}"
    );
    assert!(
        stdout
            .lines()
            .any(|line| line.starts_with("可清理") && line.contains("evil\\n")),
        "路径须以转义形式显示在同一状态行: {stdout}"
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// 对照场景中的正向契约（修复后必须继续通过）
// ---------------------------------------------------------------------------

#[test]
fn s02_hard_link_outside_candidate_contributes_zero_bytes() -> TestResult {
    let sandbox = Sandbox::new()?;
    sandbox.write_config(&sandbox.default_config_body())?;
    let project = sandbox.projects().join("hl-out");
    fs::create_dir_all(project.join("target/debug/deps"))?;
    fs::write(project.join("Cargo.toml"), "[package]\n")?;
    File::create(project.join("target/debug/.cargo-lock"))?;
    fs::write(project.join("target/debug/a.bin"), vec![3u8; 4096])?;
    let outside = sandbox.projects().join("elsewhere.bin");
    fs::hard_link(project.join("target/debug/a.bin"), &outside)?;
    expired_tree(&sandbox.projects())?;
    let output = sandbox.dry_run()?;
    let (stdout, _) = text(&output);
    assert_eq!(code(&output), 0, "{stdout}");
    let row = candidate_row(&stdout, "hl-out/target").unwrap_or_default();
    assert!(
        row.contains(" 0 B "),
        "外部链接仍在时该文件贡献零: {stdout}"
    );
    Ok(())
}

#[test]
fn s07_busy_lock_inside_excluded_subtree_is_not_probed() -> TestResult {
    let sandbox = Sandbox::new()?;
    let project = sandbox.projects().join("excl");
    fs::create_dir_all(project.join("target/debug/deps"))?;
    fs::create_dir_all(project.join("target/keep"))?;
    fs::write(project.join("Cargo.toml"), "[package]\n")?;
    File::create(project.join("target/debug/.cargo-lock"))?;
    fs::write(project.join("target/debug/deps/x.rlib"), b"x")?;
    let keep_lock = project.join("target/keep/.cargo-lock");
    File::create(&keep_lock)?;
    expired_tree(&sandbox.projects())?;
    let body = format!(
        "scan_roots = [\"{}\"]\nexclude_paths = [\"{}\"]\n[logging]\nlog_dir = \"{}\"\n",
        sandbox.projects().display(),
        project.join("target/keep").display(),
        sandbox.log_dir().display()
    );
    sandbox.write_config(&body)?;
    let _held = HeldLock::acquire(&keep_lock)?;
    let output = sandbox.dry_run()?;
    let (stdout, _) = text(&output);
    assert_eq!(code(&output), 0, "{stdout}");
    let row = candidate_row(&stdout, "excl/target").unwrap_or_default();
    assert!(
        row.starts_with("选择性清理"),
        "排除子树内的占用锁不得参与探测: {stdout}"
    );
    Ok(())
}

#[test]
fn s08_non_standard_cargo_layout_is_not_licensed() -> TestResult {
    let sandbox = Sandbox::new()?;
    sandbox.write_config(&sandbox.default_config_body())?;
    let project = sandbox.projects().join("odd");
    fs::create_dir_all(project.join("target/custom/deps"))?;
    fs::write(project.join("Cargo.toml"), "[package]\n")?;
    File::create(project.join("target/custom/.cargo-lock"))?;
    expired_tree(&sandbox.projects())?;
    let output = sandbox.dry_run()?;
    let (stdout, _) = text(&output);
    assert_eq!(code(&output), 0, "{stdout}");
    assert!(
        candidate_row(&stdout, "odd/target").is_none(),
        "非标准布局无证据: {stdout}"
    );
    Ok(())
}

#[test]
fn s09_cross_target_layout_is_licensed() -> TestResult {
    let sandbox = Sandbox::new()?;
    sandbox.write_config(&sandbox.default_config_body())?;
    let project = sandbox.projects().join("cross");
    fs::create_dir_all(project.join("target/x86_64-unknown-linux-gnu/release/deps"))?;
    fs::write(project.join("Cargo.toml"), "[package]\n")?;
    File::create(project.join("target/x86_64-unknown-linux-gnu/release/.cargo-lock"))?;
    expired_tree(&sandbox.projects())?;
    let output = sandbox.dry_run()?;
    let (stdout, _) = text(&output);
    assert_eq!(code(&output), 0, "{stdout}");
    assert!(
        candidate_row(&stdout, "cross/target").is_some_and(|row| row.starts_with("可清理")),
        "{stdout}"
    );
    Ok(())
}

#[test]
fn s10_cargo_and_maven_sharing_target_keep_closed_license() -> TestResult {
    let sandbox = Sandbox::new()?;
    sandbox.write_config(&sandbox.default_config_body())?;
    let project = sandbox.projects().join("shared");
    fs::create_dir_all(project.join("target/debug/deps"))?;
    fs::write(project.join("Cargo.toml"), "[package]\n")?;
    fs::write(project.join("pom.xml"), "<project/>")?;
    File::create(project.join("target/debug/.cargo-lock"))?;
    expired_tree(&sandbox.projects())?;
    let output = sandbox.dry_run()?;
    let (stdout, _) = text(&output);
    assert_eq!(code(&output), 0, "{stdout}");
    assert!(
        candidate_row(&stdout, "shared/target").is_none(),
        "Maven 关闭许可须阻止共享目录: {stdout}"
    );
    Ok(())
}

#[test]
fn s04_deep_noclean_marker_protects_whole_candidate() -> TestResult {
    let sandbox = Sandbox::new()?;
    build_expired_projects(&sandbox)?;
    fs::write(
        sandbox
            .projects()
            .join("demo-rs/target/debug/deps/.noclean"),
        b"",
    )?;
    sandbox.write_config(&sandbox.default_config_body())?;
    let output = sandbox.dry_run()?;
    let (stdout, _) = text(&output);
    assert!(
        candidate_row(&stdout, "demo-rs/target")
            .is_some_and(|row| row.starts_with("跳过(豁免标记)")),
        "{stdout}"
    );
    Ok(())
}

#[test]
fn r01_history_named_like_rotated_log_is_refused_and_untouched() -> TestResult {
    // 场景 15：历史文件与轮转日志直接重名（同一日志目录内的 dustoff.log.1）。
    let sandbox = Sandbox::new()?;
    let logs = sandbox.log_dir();
    fs::create_dir_all(&logs)?;
    let rotated = logs.join("dustoff.log.1");
    fs::write(&rotated, b"history record\n")?;
    let config = sandbox.root().join("conf/direct-name.toml");
    let body = format!(
        "scan_roots = [\"{}\"]\n[logging]\nlog_dir = \"{}\"\nhistory_file = \"{}\"\n",
        sandbox.projects().display(),
        logs.display(),
        rotated.display()
    );
    write_config_at(&config, &body)?;
    let output = dry_run_with(&sandbox, &config)?;
    let (stdout, stderr) = text(&output);
    assert_eq!(code(&output), 1, "stdout: {stdout}\nstderr: {stderr}");
    assert!(stderr.contains("logging.history_file"), "{stderr}");
    assert_eq!(
        fs::read(&rotated)?,
        b"history record\n",
        "被拒绝的历史路径不得被读写或轮转"
    );
    assert!(
        !logs.join("dustoff.log").exists(),
        "配置被拒绝时不得创建运行日志"
    );
    Ok(())
}
