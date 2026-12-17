#![cfg(target_os = "linux")]
//! P5 真实清理端到端测试：受限永久删除、选择性清理、边界互斥、硬链接计量与故障传播。
//!
//! 全部用例在 TempDir 沙箱内运行，HOME / XDG_* 指向沙箱，绝不触碰真实用户目录。
//! 挂载与系统调用故障用例依赖 `unshare -Urm` 与 `strace`，不可用时直接失败而不静默跳过。

#[path = "common/cargo_build.rs"]
mod cargo_build;
mod common;

use common::*;
use serde_json::Value;
use std::fs::{self, File};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

fn parse_history(sandbox: &Sandbox) -> Result<Value, Box<dyn std::error::Error>> {
    let out = sandbox.dustoff(&["history", "--all", "--json"])?;
    let (stdout, stderr) = text(&out);
    assert_eq!(code(&out), 0, "history failed: {stdout}\n{stderr}");
    Ok(serde_json::from_str(&stdout)?)
}

#[test]
fn selective_cleanup_respects_excludes_markers_and_independent_roots() -> TestResult {
    let sandbox = Sandbox::new()?;
    build_expired_projects(&sandbox)?;

    let rs_keep = sandbox.projects().join("demo-rs/target/keep");
    fs::create_dir_all(&rs_keep)?;
    fs::write(rs_keep.join("important.bin"), b"keep-me")?;

    let shielded = sandbox.projects().join("shielded-js");
    fs::create_dir_all(shielded.join("node_modules/pkg"))?;
    fs::write(shielded.join("package.json"), "{\"name\":\"shielded\"}")?;
    fs::write(
        shielded.join("node_modules/.package-lock.json"),
        "{\"lockfileVersion\":3,\"packages\":{}}",
    )?;
    fs::write(shielded.join("node_modules/.noclean"), b"hold")?;

    let extra_root = sandbox.root().join("extra_root");
    fs::create_dir_all(extra_root.join("indep-js/node_modules/dep"))?;
    fs::write(
        extra_root.join("indep-js/package.json"),
        "{\"name\":\"indep\"}",
    )?;
    fs::write(
        extra_root.join("indep-js/node_modules/.package-lock.json"),
        "{\"lockfileVersion\":3,\"packages\":{}}",
    )?;
    fs::write(
        extra_root.join("indep-js/node_modules/dep/index.js"),
        b"console.log(1);",
    )?;

    age_tree(&sandbox.projects(), 10)?;
    age_tree(&extra_root, 10)?;

    sandbox.write_config(
        "scan_roots = [\"{root}/projects\", \"{root}/extra_root\"]\n\
         exclude_paths = [\"{root}/projects/demo-rs/target/keep\"]\n\
         default_idle_time = \"72h\"\n\
         [logging]\nlog_dir = \"{root}/logs\"\n",
    )?;

    let keep_before = snapshot(&rs_keep)?;
    let shielded_before = snapshot(&shielded)?;

    let output = sandbox.dustoff(&["run"])?;
    let (stdout, stderr) = text(&output);
    assert_eq!(code(&output), 0, "stdout: {stdout}\nstderr: {stderr}");

    // 选择性清理：target 自身及排除子树保留，其余过期产物删除。
    assert!(sandbox.projects().join("demo-rs/target").is_dir());
    assert!(
        !sandbox
            .projects()
            .join("demo-rs/target/debug/deps/lib.rlib")
            .exists()
    );
    assert_eq!(snapshot(&rs_keep)?, keep_before);
    assert_eq!(snapshot(&shielded)?, shielded_before);

    // 非选择性候选及独立根完全删除。
    assert!(!sandbox.projects().join("demo-js/node_modules").exists());
    assert!(!extra_root.join("indep-js/node_modules").exists());

    let hist = parse_history(&sandbox)?;
    assert_eq!(hist["summary"]["total_records"], 3, "{hist}");
    let records = hist["records"].as_array().ok_or("records array")?;
    assert!(
        records.iter().any(|r| {
            r["artifact_path"]
                .as_str()
                .is_some_and(|p| p.ends_with("demo-rs/target"))
                && r["status"] == "cleaned"
        }),
        "{hist}"
    );
    assert!(
        records.iter().any(|r| {
            r["artifact_path"]
                .as_str()
                .is_some_and(|p| p.ends_with("indep-js/node_modules"))
                && r["status"] == "deleted"
        }),
        "{hist}"
    );

    // 运行后 dry-run 仍保持安全与只读。
    let dry_before = snapshot(&sandbox.projects())?;
    let dry = sandbox.dry_run()?;
    assert_eq!(code(&dry), 0);
    let (dry_out, _) = text(&dry);
    assert!(
        candidate_row(&dry_out, "demo-rs/target").is_none(),
        "清理后的空 target 不应再作为可清理候选出现: {dry_out}"
    );
    assert_eq!(snapshot(&sandbox.projects())?, dry_before);
    Ok(())
}

#[test]
fn preserved_nested_mount_root_is_cleaned_without_false_overlap() -> TestResult {
    let sandbox = Sandbox::new()?;
    let rs = sandbox.projects().join("demo-rs");
    fs::create_dir_all(rs.join("target/debug/deps"))?;
    fs::create_dir_all(rs.join("target/nested_root"))?;
    fs::write(rs.join("Cargo.toml"), "[package]\nname = \"demo\"\n")?;
    File::create(rs.join("target/debug/.cargo-lock"))?;
    fs::write(rs.join("target/debug/deps/lib.rlib"), b"outer")?;

    let other_fs = sandbox.root().join("indep_js_source");
    fs::create_dir_all(other_fs.join("sub-js/node_modules/pkg"))?;
    fs::write(other_fs.join("sub-js/package.json"), "{\"name\":\"sub\"}")?;
    fs::write(
        other_fs.join("sub-js/node_modules/.package-lock.json"),
        "{\"lockfileVersion\":3,\"packages\":{}}",
    )?;
    fs::write(other_fs.join("sub-js/node_modules/pkg/x.js"), b"x")?;

    age_tree(&sandbox.projects(), 10)?;
    age_tree(&other_fs, 10)?;

    sandbox.write_config(
        "scan_roots = [\"{root}/projects\", \"{root}/projects/demo-rs/target/nested_root\"]\n\
         default_idle_time = \"72h\"\n\
         [logging]\nlog_dir = \"{root}/logs\"\n",
    )?;

    // 将 indep_js_source 绑定挂载到 nested_root，使 nested_root 成为独立受保护扫描根而不阻塞外层清理。
    let mnt = rs.join("target/nested_root");
    let output = Command::new("unshare")
        .args([
            "-Urm",
            "sh",
            "-c",
            "mount --bind \"$1\" \"$2\" && shift 2 && exec \"$@\"",
            "sh",
        ])
        .arg(&other_fs)
        .arg(&mnt)
        .arg(env!("CARGO_BIN_EXE_dustoff"))
        .arg("-c")
        .arg(sandbox.config())
        .arg("run")
        .env("HOME", sandbox.home())
        .env("XDG_CONFIG_HOME", sandbox.home().join(".config"))
        .current_dir(sandbox.root())
        .output()
        .map_err(|err| format!("无法运行 unshare: {err}"))?;
    let (stdout, stderr) = text(&output);
    assert_eq!(code(&output), 0, "stdout: {stdout}\nstderr: {stderr}");
    assert!(!rs.join("target/debug/deps/lib.rlib").exists());
    assert!(!other_fs.join("sub-js/node_modules").exists());
    Ok(())
}

#[test]
fn mount_boundary_inside_candidate_is_preserved_in_real_run() -> TestResult {
    let sandbox = Sandbox::new()?;
    sandbox.write_config(&sandbox.default_config_body())?;
    build_expired_projects(&sandbox)?;

    let target = sandbox.projects().join("demo-rs/target");
    let mnt = target.join("mounted_sub");
    fs::create_dir_all(&mnt)?;
    let sentinel = sandbox.root().join("sentinel_mount");
    fs::create_dir_all(&sentinel)?;
    fs::write(sentinel.join("keep.txt"), b"mount-sentinel")?;
    age_tree(&sandbox.projects(), 10)?;
    age_tree(&sentinel, 10)?;

    let output = Command::new("unshare")
        .args([
            "-Urm",
            "sh",
            "-c",
            "mount --bind \"$1\" \"$2\" && shift 2 && exec \"$@\"",
            "sh",
        ])
        .arg(&sentinel)
        .arg(&mnt)
        .arg(env!("CARGO_BIN_EXE_dustoff"))
        .arg("-c")
        .arg(sandbox.config())
        .arg("run")
        .env("HOME", sandbox.home())
        .env("XDG_CONFIG_HOME", sandbox.home().join(".config"))
        .current_dir(sandbox.root())
        .output()
        .map_err(|err| format!("无法运行 unshare: {err}"))?;

    let (stdout, stderr) = text(&output);
    assert_eq!(code(&output), 0, "stdout: {stdout}\nstderr: {stderr}");
    assert_eq!(
        fs::read(sentinel.join("keep.txt"))?,
        b"mount-sentinel",
        "挂载目标内容不得被删除"
    );
    assert!(target.is_dir() && mnt.is_dir(), "挂载点与父目录须保留");
    assert!(
        !target.join("debug/deps/lib.rlib").exists(),
        "普通兄弟产物须清理"
    );
    assert!(!sandbox.projects().join("demo-js/node_modules").exists());

    let hist = parse_history(&sandbox)?;
    let records = hist["records"].as_array().ok_or("records")?;
    assert!(
        records.iter().any(|r| {
            r["artifact_path"]
                .as_str()
                .is_some_and(|p| p.ends_with("demo-rs/target"))
                && r["status"] == "cleaned"
        }),
        "{hist}"
    );
    Ok(())
}

fn setup_two_projects_with_shared_link(
    sandbox: &Sandbox,
    unique_a: usize,
    shared_len: usize,
    unique_b: usize,
) -> Result<(std::path::PathBuf, std::path::PathBuf), Box<dyn std::error::Error>> {
    let a = sandbox.projects().join("a-rs");
    let b = sandbox.projects().join("b-rs");
    for (dir, unique) in [(&a, unique_a), (&b, unique_b)] {
        fs::create_dir_all(dir.join("target/debug/deps"))?;
        fs::write(dir.join("Cargo.toml"), "[package]\nname = \"demo\"\n")?;
        File::create(dir.join("target/debug/.cargo-lock"))?;
        fs::write(dir.join("target/debug/deps/unique.bin"), vec![b'u'; unique])?;
    }
    let shared_a = a.join("target/debug/deps/shared.bin");
    let shared_b = b.join("target/debug/deps/shared.bin");
    fs::write(&shared_a, vec![b's'; shared_len])?;
    fs::hard_link(&shared_a, &shared_b)?;
    age_tree(&sandbox.projects(), 10)?;
    Ok((shared_a, shared_b))
}

#[test]
fn shared_hard_link_credits_last_link_only_and_partial_failure_credits_zero() -> TestResult {
    // 1) 双方均成功删除时，共享文件字节仅在最后链接移除时记入一次。
    let sandbox = Sandbox::new()?;
    sandbox.write_config(&sandbox.default_config_body())?;
    let shared_len = 1_048_576;
    let unique_a = 1024;
    let unique_b = 2048;
    let (_sa, _sb) = setup_two_projects_with_shared_link(&sandbox, unique_a, shared_len, unique_b)?;

    let out = sandbox.dustoff(&["run"])?;
    let (stdout, stderr) = text(&out);
    assert_eq!(code(&out), 0, "stdout: {stdout}\nstderr: {stderr}");

    let hist = parse_history(&sandbox)?;
    let total_reclaimed = hist["summary"]["reclaimed_bytes"]
        .as_u64()
        .ok_or("reclaimed_bytes")?;
    assert_eq!(
        total_reclaimed,
        (unique_a + unique_b + shared_len) as u64,
        "{hist}"
    );
    let records = hist["records"].as_array().ok_or("records")?;
    let has_last_only = records
        .iter()
        .filter(|r| r["reclaimed_bytes"].as_u64().unwrap_or(0) >= shared_len as u64)
        .count();
    assert_eq!(has_last_only, 1, "共享字节只能归入最后链接方一次: {hist}");

    // 2) 第一方成功删除后，第二方因目录权限只读无法移除最后链接 -> 第二方为 partial，共享字节记 0，退出码 2。
    let sandbox2 = Sandbox::new()?;
    sandbox2.write_config(&sandbox2.default_config_body())?;
    let (_sa2, sb2) =
        setup_two_projects_with_shared_link(&sandbox2, unique_a, shared_len, unique_b)?;
    let locked_parent = sb2.parent().ok_or("parent")?.to_path_buf();
    // BTreeMap 按字典序先处理 00_pre 再进入 debug/deps，确保先释放唯一文件后因 0555 停止，从而稳定命中 partial。
    let pre_dir = sandbox2.projects().join("b-rs/target/00_pre");
    fs::create_dir_all(&pre_dir)?;
    fs::write(pre_dir.join("unique_outer.bin"), vec![b'o'; 4096])?;
    age_tree(&sandbox2.projects(), 10)?;
    fs::set_permissions(&locked_parent, fs::Permissions::from_mode(0o555))?;

    let out2 = sandbox2.dustoff(&["run"])?;
    // 清理前先恢复目录权限以便 TempDir 自动回收。
    let restore = fs::set_permissions(&locked_parent, fs::Permissions::from_mode(0o755));
    restore?;

    let (stdout2, stderr2) = text(&out2);
    assert_eq!(code(&out2), 2, "stdout: {stdout2}\nstderr: {stderr2}");
    assert!(sb2.exists(), "最后链接未被移除，文件必须仍在盘上");

    let hist2 = parse_history(&sandbox2)?;
    let total2 = hist2["summary"]["reclaimed_bytes"]
        .as_u64()
        .ok_or("reclaimed_bytes")?;
    assert!(
        total2 < shared_len as u64,
        "未移除的最后链接不得计入释放量: {hist2}"
    );
    let recs2 = hist2["records"].as_array().ok_or("records2")?;
    assert!(
        recs2.iter().any(|r| {
            r["artifact_path"]
                .as_str()
                .is_some_and(|p| p.ends_with("b-rs/target"))
                && r["status"] == "partial"
                && r["reclaimed_bytes"].as_u64().unwrap_or(u64::MAX) < shared_len as u64
        }),
        "{hist2}"
    );
    Ok(())
}

#[test]
fn run_files_inside_candidate_are_protected_and_never_deleted() -> TestResult {
    let sandbox = Sandbox::new()?;
    let rs = sandbox.projects().join("demo-rs");
    fs::create_dir_all(rs.join("target/debug/deps"))?;
    let audit = rs.join("target/audit");
    let fake_home = audit.join("home");
    let lock_dir = fake_home.join(".local/share/dustoff");
    fs::create_dir_all(&lock_dir)?;
    fs::write(rs.join("Cargo.toml"), "[package]\nname = \"demo\"\n")?;
    File::create(rs.join("target/debug/.cargo-lock"))?;
    fs::write(rs.join("target/debug/deps/lib.rlib"), b"rlib")?;
    // 预先落位历史文件、实例锁与配置文件并一同回拨，验证选择性清理删除普通产物且保留运行文件。
    let hist_file = audit.join("history.jsonl");
    File::create(&hist_file)?;
    File::create(lock_dir.join("dustoff.lock"))?;
    let cfg_in_cand = audit.join("config.toml");
    fs::write(
        &cfg_in_cand,
        format!(
            "scan_roots = [\"{}/projects\"]\n\
             default_idle_time = \"72h\"\n\
             [logging]\n\
             log_dir = \"{}/logs\"\n\
             history_file = \"{}\"\n",
            sandbox.root().display(),
            sandbox.root().display(),
            hist_file.display(),
        ),
    )?;
    age_tree(&sandbox.projects(), 10)?;

    let out = Command::new(env!("CARGO_BIN_EXE_dustoff"))
        .env("HOME", &fake_home)
        .env("XDG_CONFIG_HOME", fake_home.join(".config"))
        .arg("-c")
        .arg(&cfg_in_cand)
        .arg("run")
        .current_dir(sandbox.root())
        .output()?;
    let (stdout, stderr) = text(&out);
    assert_eq!(code(&out), 0, "stdout: {stdout}\nstderr: {stderr}");

    assert!(
        !rs.join("target/debug/deps/lib.rlib").exists(),
        "普通产物须删: stdout={stdout}\nstderr={stderr}"
    );
    assert!(hist_file.is_file(), "history.jsonl 须受保护保留");
    assert!(cfg_in_cand.is_file(), "config.toml 须受保护保留");
    assert!(
        lock_dir.join("dustoff.lock").is_file(),
        "dustoff.lock 须受保护保留"
    );

    // 2) 运行日志及日志锁位于候选内部时同样受保护且不会被删除。
    let sandbox2 = Sandbox::new()?;
    let rs2 = sandbox2.projects().join("demo-rs2");
    fs::create_dir_all(rs2.join("target/debug/deps"))?;
    fs::write(rs2.join("Cargo.toml"), "[package]\nname = \"demo2\"\n")?;
    File::create(rs2.join("target/debug/.cargo-lock"))?;
    fs::write(rs2.join("target/debug/deps/lib.rlib"), b"rlib")?;
    age_tree(&sandbox2.projects(), 10)?;
    sandbox2.write_config(
        "scan_roots = [\"{root}/projects\"]\n\
         default_idle_time = \"72h\"\n\
         [logging]\n\
         log_dir = \"{root}/projects/demo-rs2/target/logs\"\n",
    )?;
    let out2 = sandbox2.dustoff(&["run"])?;
    let (stdout2, stderr2) = text(&out2);
    assert_eq!(code(&out2), 0, "stdout: {stdout2}\nstderr: {stderr2}");
    assert!(rs2.join("target/logs/dustoff.log").is_file());
    assert!(rs2.join("target/logs/dustoff-log.lock").is_file());
    Ok(())
}

#[test]
fn real_cargo_build_lock_records_skipped_locked_and_keeps_target() -> TestResult {
    let sandbox = Sandbox::new()?;
    sandbox.write_config(&sandbox.default_config_body())?;
    let live = sandbox.projects().join("live-rs");
    cargo_build::while_building(sandbox.root(), &live, || {
        age_tree(&sandbox.projects(), 10)?;
        let before = snapshot(&live)?;
        let out = sandbox.dustoff(&["run"])?;
        let (stdout, stderr) = text(&out);
        assert_eq!(code(&out), 0, "stdout: {stdout}\nstderr: {stderr}");
        assert_eq!(snapshot(&live)?, before);
        Ok(())
    })?;

    let hist = parse_history(&sandbox)?;
    assert_eq!(hist["summary"]["total_records"], 1, "{hist}");
    assert_eq!(hist["records"][0]["status"], "skipped_locked", "{hist}");
    assert_eq!(hist["records"][0]["reclaimed_bytes"], 0, "{hist}");
    Ok(())
}

#[test]
fn runlog_and_history_append_failures_stop_real_run_cleanly() -> TestResult {
    // 1) RunLog 初始化即被目录占用 -> 退出 1，不删除任何产物。
    let sandbox = Sandbox::new()?;
    sandbox.write_config(&sandbox.default_config_body())?;
    build_expired_projects(&sandbox)?;
    fs::create_dir_all(sandbox.log_dir().join("dustoff.log"))?;
    let before = snapshot(&sandbox.projects())?;

    let out = sandbox.dustoff(&["run"])?;
    let (stdout, stderr) = text(&out);
    assert_eq!(code(&out), 1, "stdout: {stdout}\nstderr: {stderr}");
    assert!(stderr.contains("ERROR"), "{stderr}");
    assert_eq!(snapshot(&sandbox.projects())?, before);

    // 2) 历史追加 EIO（when=1）：第一个候选删除后历史写入失败并停止第二个候选，退出 1。
    let sandbox2 = Sandbox::new()?;
    sandbox2.write_config(&sandbox2.default_config_body())?;
    build_expired_projects(&sandbox2)?;
    let history_path = sandbox2.home().join(".local/share/dustoff/history.jsonl");
    let trace = sandbox2.root().join("hist_eio.trace");
    let out2 = Command::new("strace")
        .args(["-yy", "-P"])
        .arg(&history_path)
        .args([
            "-e",
            "trace=write",
            "-e",
            "inject=write:error=EIO:when=1",
            "-o",
        ])
        .arg(&trace)
        .arg(env!("CARGO_BIN_EXE_dustoff"))
        .env("HOME", sandbox2.home())
        .env("XDG_CONFIG_HOME", sandbox2.home().join(".config"))
        .arg("-c")
        .arg(sandbox2.config())
        .arg("run")
        .current_dir(sandbox2.root())
        .output()?;
    let (stdout2, stderr2) = text(&out2);
    assert_eq!(code(&out2), 1, "stdout: {stdout2}\nstderr: {stderr2}");
    let trace_text = fs::read_to_string(&trace)?;
    assert!(
        trace_text.contains("INJECTED") && trace_text.contains("EIO"),
        "{trace_text}"
    );
    assert!(
        stderr2.contains("审计缺口"),
        "应明确报告审计缺口: {stderr2}"
    );
    let remaining = usize::from(sandbox2.projects().join("demo-rs/target").exists())
        + usize::from(sandbox2.projects().join("demo-js/node_modules").exists());
    assert_eq!(
        remaining, 1,
        "第一个候选审计缺口后必须停止第二个候选: stdout={stdout2} stderr={stderr2}"
    );
    Ok(())
}

#[test]
fn unlinkat_eio_records_unknown_with_measurement_incomplete_and_continues() -> TestResult {
    let sandbox = Sandbox::new()?;
    sandbox.write_config(&sandbox.default_config_body())?;
    let a = sandbox.projects().join("a-rs");
    fs::create_dir_all(a.join("target/debug/deps"))?;
    fs::write(a.join("Cargo.toml"), "[package]\nname = \"a\"\n")?;
    File::create(a.join("target/debug/.cargo-lock"))?;
    fs::write(a.join("target/debug/deps/lib.rlib"), b"123456")?;

    let z = sandbox.projects().join("z-js");
    fs::create_dir_all(z.join("node_modules/pkg"))?;
    fs::write(z.join("package.json"), "{\"name\":\"z\"}")?;
    fs::write(
        z.join("node_modules/.package-lock.json"),
        "{\"lockfileVersion\":3,\"packages\":{}}",
    )?;
    fs::write(z.join("node_modules/pkg/a.js"), b"ok")?;
    age_tree(&sandbox.projects(), 10)?;

    let trace = sandbox.root().join("unlink_eio.trace");
    let out = Command::new("strace")
        .args([
            "-f",
            "-e",
            "trace=unlinkat",
            "-e",
            "inject=unlinkat:error=EIO:when=1",
            "-o",
        ])
        .arg(&trace)
        .arg(env!("CARGO_BIN_EXE_dustoff"))
        .env("HOME", sandbox.home())
        .env("XDG_CONFIG_HOME", sandbox.home().join(".config"))
        .arg("-c")
        .arg(sandbox.config())
        .arg("run")
        .current_dir(sandbox.root())
        .output()?;

    let (stdout, stderr) = text(&out);
    assert_eq!(code(&out), 2, "stdout: {stdout}\nstderr: {stderr}");
    let trace_text = fs::read_to_string(&trace)?;
    assert!(
        trace_text.contains("INJECTED") && trace_text.contains("EIO"),
        "{trace_text}"
    );

    let hist = parse_history(&sandbox)?;
    let records = hist["records"].as_array().ok_or("records")?;
    assert_eq!(records.len(), 2, "两个独立候选均应落盘: {hist}");
    let unk = records
        .iter()
        .find(|r| r["status"] == "unknown")
        .ok_or("missing unknown record")?;
    assert!(
        unk["error"]
            .as_str()
            .is_some_and(|e| e.contains("[measurement_incomplete]")),
        "{unk}"
    );
    assert!(
        records.iter().any(|r| r["status"] == "deleted"),
        "局部 unknown 不得阻塞另一独立候选: {hist}"
    );
    assert!(!has_residual_node(&z));
    Ok(())
}

fn has_residual_node(project: &Path) -> bool {
    project.join("node_modules").exists()
}

#[test]
fn lock_contention_skips_real_run_without_deleting_and_exits_zero() -> TestResult {
    let sandbox = Sandbox::new()?;
    sandbox.write_config(&sandbox.default_config_body())?;
    build_expired_projects(&sandbox)?;
    fs::create_dir_all(sandbox.log_dir())?;
    let lock_path = sandbox.log_dir().join("dustoff-log.lock");
    let _held = HeldLock::acquire(&lock_path)?;
    let before = snapshot(&sandbox.projects())?;

    let out = sandbox.dustoff(&["run"])?;
    let (stdout, stderr) = text(&out);
    assert_eq!(code(&out), 0, "stdout: {stdout}\nstderr: {stderr}");
    assert!(stderr.contains("本轮跳过"), "{stderr}");
    assert_eq!(snapshot(&sandbox.projects())?, before);
    Ok(())
}
