#![cfg(windows)]
//! Windows 原生条件测试：扫描、构建锁及 Junction 与重解析点边界（docs/design/cleanup-safety.md#windows-内部-junction）。
//!
//! 仅在 Windows 上编译与运行；Linux 主机只能做交叉静态检查（`cargo check --target x86_64-pc-windows-gnu
//! --all-targets`），不能证明这些用例在原生 Windows 上通过。所有对象位于 TempDir 沙箱内，Junction
//! 的目标是沙箱内候选范围之外的哨兵目录，用例结束后核对哨兵内容未变。
//! Junction 以 `mklink /J` 创建，不需要管理员权限。

use std::fs::{self, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use std::process::{Command, Output};
use std::time::{Duration, SystemTime};

#[path = "common/cargo_build.rs"]
mod cargo_build;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
const FILE_WRITE_ATTRIBUTES: u32 = 0x0100;

fn slash(path: &Path) -> String {
    path.display().to_string().replace('\\', "/")
}

fn make_junction(link: &Path, target: &Path) -> io::Result<()> {
    // 为 cmd 内置的 mklink 使用 Windows 原生路径分隔符。
    let link: std::path::PathBuf = link.components().collect();
    let target: std::path::PathBuf = target.components().collect();
    let output = Command::new("cmd")
        .args(["/D", "/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()?;
    if output.status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "mklink /J 失败: {}{}",
            String::from_utf8_lossy(&output.stderr),
            String::from_utf8_lossy(&output.stdout)
        )))
    }
}

/// 把树内普通文件与目录的修改时间回拨 10 天；不跟随链接或 Junction。
fn age_tree(dir: &Path) -> io::Result<()> {
    let old = SystemTime::now() - Duration::from_secs(10 * 24 * 3600);
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            continue; // Junction 与符号链接的 is_symlink 在 Windows 上为真，不跟随
        }
        if file_type.is_dir() {
            age_tree(&entry.path())?;
        }
        set_mtime(&entry.path(), old)?;
    }
    set_mtime(dir, old)
}

fn set_mtime(path: &Path, time: SystemTime) -> io::Result<()> {
    let file = OpenOptions::new()
        .access_mode(FILE_WRITE_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    file.set_modified(time)
}

struct Env {
    dir: tempfile::TempDir,
}

impl Env {
    fn new() -> io::Result<Self> {
        let dir = tempfile::tempdir()?;
        for name in ["home", "local", "projects", "sentinel"] {
            fs::create_dir_all(dir.path().join(name))?;
        }
        Ok(Self { dir })
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }

    fn dry_run(&self) -> io::Result<Output> {
        self.run(&["run", "--dry-run"])
    }

    fn run(&self, args: &[&str]) -> io::Result<Output> {
        let config = self.root().join("config.toml");
        fs::write(
            &config,
            format!(
                "scan_roots = [\"{}\"]\ndefault_idle_time = \"72h\"\n[logging]\nlog_dir = \"{}\"\n",
                slash(&self.root().join("projects")),
                slash(&self.root().join("logs"))
            ),
        )?;
        Command::new(env!("CARGO_BIN_EXE_dustoff"))
            .env("USERPROFILE", self.root().join("home"))
            .env("LOCALAPPDATA", self.root().join("local"))
            .env("APPDATA", self.root().join("local"))
            .arg("-c")
            .arg(&config)
            .args(args)
            .current_dir(self.root())
            .output()
    }

    /// 哨兵：含标记、构建锁与大文件，经 Junction 访问即会改变预演结论或计量。
    fn sentinel(&self) -> io::Result<std::path::PathBuf> {
        let sentinel = self.root().join("sentinel");
        fs::write(sentinel.join(".noclean"), b"")?;
        fs::write(sentinel.join(".cargo-lock"), b"")?;
        fs::write(sentinel.join("big.bin"), vec![b'S'; 3 * 1024 * 1024])?;
        Ok(sentinel)
    }
}

fn text(output: &Output) -> (String, String) {
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn sentinel_state(sentinel: &Path) -> io::Result<Vec<(String, u64)>> {
    let mut out = Vec::new();
    for entry in fs::read_dir(sentinel)? {
        let entry = entry?;
        out.push((
            entry.file_name().to_string_lossy().into_owned(),
            entry.metadata()?.len(),
        ));
    }
    out.sort();
    Ok(out)
}

fn cargo_project(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir.join("target/debug/deps"))?;
    fs::write(dir.join("Cargo.toml"), "[package]\nname = \"demo\"\n")?;
    fs::write(dir.join("target/debug/.cargo-lock"), b"")?;
    fs::write(dir.join("target/debug/a.bin"), vec![b'a'; 64 * 1024])
}

#[test]
fn junction_inside_a_candidate_is_kept_uncounted_and_never_opened() -> TestResult {
    let env = Env::new()?;
    let demo = env.root().join("projects/demo");
    cargo_project(&demo)?;
    let sentinel = env.sentinel()?;
    make_junction(&demo.join("target/cache"), &sentinel)?;
    age_tree(&demo)?;
    let before = sentinel_state(&sentinel)?;
    let output = env.dry_run()?;
    let (stdout, stderr) = text(&output);
    assert_eq!(output.status.code(), Some(0), "{stdout}{stderr}");
    assert!(stdout.contains("候选 1 个"), "{stdout}");
    assert!(
        stdout.contains("KiB") && !stdout.contains("MiB"),
        "目标内容不得计入释放量: {stdout}"
    );
    assert!(
        demo.join("target/cache").exists(),
        "预演不删除任何内容，入口保留"
    );
    assert_eq!(sentinel_state(&sentinel)?, before, "哨兵内容不变");
    Ok(())
}

#[test]
fn candidate_that_is_itself_a_junction_is_never_a_candidate() -> TestResult {
    let env = Env::new()?;
    let demo = env.root().join("projects/demo");
    fs::create_dir_all(&demo)?;
    fs::write(demo.join("package.json"), b"{}")?;
    let sentinel = env.sentinel()?;
    fs::write(
        sentinel.join(".package-lock.json"),
        br#"{"lockfileVersion":3,"packages":{}}"#,
    )?;
    make_junction(&demo.join("node_modules"), &sentinel)?;
    age_tree(&demo)?;
    let before = sentinel_state(&sentinel)?;
    let output = env.dry_run()?;
    let (stdout, stderr) = text(&output);
    assert!(stdout.contains("可清理 0 个"), "{stdout}{stderr}");
    assert!(stdout.contains("候选 0 个"), "{stdout}{stderr}");
    assert_eq!(sentinel_state(&sentinel)?, before, "哨兵内容不变");
    Ok(())
}

#[test]
fn discovery_does_not_cross_a_junction_to_find_projects() -> TestResult {
    let env = Env::new()?;
    // 哨兵内是一个会产生候选的项目；经 Junction 到达时不得被发现。
    let sentinel = env.root().join("sentinel");
    cargo_project(&sentinel.join("hidden"))?;
    age_tree(&sentinel)?;
    make_junction(&env.root().join("projects/link"), &sentinel)?;
    let before = sentinel_state(&sentinel)?;
    let output = env.dry_run()?;
    let (stdout, stderr) = text(&output);
    assert!(stdout.contains("候选 0 个"), "{stdout}{stderr}");
    assert_eq!(sentinel_state(&sentinel)?, before, "哨兵内容不变");
    Ok(())
}

/// 树内一个对象的状态：相对路径、长度、修改时间、只读属性，普通文件另有全部字节。
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Node {
    relative: String,
    len: u64,
    modified: SystemTime,
    readonly: bool,
    content: Option<Vec<u8>>,
}

/// 小型夹具树的完整状态（目录项集合与普通文件内容）。只用于没有任何链接、Junction 的普通夹具：
/// 元数据一律不跟随链接读取，链接与重解析点不递归、不读取其目标内容；夹具体积很小，直接比较字节，
/// 不引入哈希或通用快照框架。
fn tree_state(dir: &Path) -> io::Result<Vec<Node>> {
    fn walk(base: &Path, dir: &Path, out: &mut Vec<Node>) -> io::Result<()> {
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            let meta = fs::symlink_metadata(&path)?;
            let relative = path
                .strip_prefix(base)
                .map_err(io::Error::other)?
                .display()
                .to_string();
            out.push(Node {
                relative,
                len: meta.len(),
                modified: meta.modified()?,
                readonly: meta.permissions().readonly(),
                content: if meta.is_file() {
                    // Windows 上 Cargo 的排他锁会拒绝读取，零长度已唯一确定全部内容。
                    Some(if meta.len() == 0 {
                        Vec::new()
                    } else {
                        fs::read(&path)
                            .map_err(|err| io::Error::other(format!("{}: {err}", path.display())))?
                    })
                } else {
                    None
                },
            });
            if meta.is_dir() {
                walk(base, &path, out)?;
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out)?;
    out.sort();
    Ok(out)
}

/// L-19 的正向对照：没有 Junction、没有任何别名的普通扫描根必须可以正常进入。
///
/// Windows 的挂载身份是实际文件对象的卷序列号，没有 Linux 的挂载快照；公共发现逻辑不得拿“没有快照”
/// 的占位值与它比较，更不得报告 mountinfo 不一致。本用例只验证端到端结果（含产物树的目录项、文件内容、
/// 长度、修改时间与只读属性不变），不断言卷序列号的具体取值（非零不是产品准入条件；Linux 上以显式非零
/// 观察值验证同一条公共路径）。
#[test]
fn an_ordinary_scan_root_is_entered_and_its_stale_artifact_found() -> TestResult {
    let env = Env::new()?;
    let demo = env.root().join("projects/demo");
    cargo_project(&demo)?;
    age_tree(&demo)?;
    let before = tree_state(&demo)?;
    let output = env.dry_run()?;
    let (stdout, stderr) = text(&output);
    assert_eq!(output.status.code(), Some(0), "{stdout}{stderr}");
    assert!(
        stdout.contains("候选 1 个 | 可清理 1 个 | 选择性清理 0 个 | 跳过 0 个 | 故障 0 个"),
        "{stdout}"
    );
    assert!(stdout.contains("Cargo"), "{stdout}");
    assert!(
        stdout.contains("KiB") && !stdout.contains("MiB"),
        "释放量应为 KiB 量级: {stdout}"
    );
    for text in [&stdout, &stderr] {
        assert!(
            !text.contains("挂载信息") && !text.contains("mountinfo") && !text.contains("[故障]"),
            "不得出现快照核验错误: {stdout}{stderr}"
        );
    }
    assert_eq!(
        tree_state(&demo)?,
        before,
        "预演不改变产物的目录项、内容与属性"
    );
    assert!(!history_files(&env.root().join("local"))?, "预演不写入历史");
    Ok(())
}

fn history_files(dir: &Path) -> io::Result<bool> {
    if !dir.exists() {
        return Ok(false);
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_lowercase();
        if name.contains("history")
            || (entry.file_type()?.is_dir() && history_files(&entry.path())?)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

#[test]
fn long_unicode_project_path_is_scanned_without_changes() -> TestResult {
    use std::os::windows::ffi::OsStrExt;
    let env = Env::new()?;
    let root = env.root().join("projects");
    let project = root
        .join("长路径项目".repeat(26))
        .join("构建测试".repeat(32));
    assert!(project.as_os_str().encode_wide().count() > 260);
    cargo_project(&project)?;
    age_tree(&root)?;
    let before = tree_state(&root)?;
    let output = env.dry_run()?;
    let (out, err) = text(&output);
    assert_eq!(output.status.code(), Some(0), "{out}{err}");
    assert!(
        out.contains("候选 1 个 | 可清理 1 个") && out.contains("64.00 KiB"),
        "{out}"
    );
    assert!(
        out.contains(&project.join("target").display().to_string()),
        "{out}"
    );
    assert_eq!(tree_state(&root)?, before);
    assert!(!history_files(&env.root().join("local"))?);
    Ok(())
}

#[test]
fn sharing_denial_is_local_and_is_not_reported_as_a_busy_lock() -> TestResult {
    let env = Env::new()?;
    let root = env.root().join("projects");
    cargo_project(&root.join("blocked"))?;
    cargo_project(&root.join("free"))?;
    age_tree(&root)?;
    let before = tree_state(&root)?;
    let held = OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(root.join("blocked/target/debug/.cargo-lock"))?;
    let output = env.dry_run()?;
    drop(held);
    let (out, err) = text(&output);
    assert_eq!(output.status.code(), Some(2), "{out}{err}");
    assert!(out.contains("候选 2 个 | 可清理 1 个 | 选择性清理 0 个 | 跳过 0 个 | 故障 1 个 | 预计可释放 64.00 KiB"), "{out}");
    assert!(
        out.lines()
            .any(|l| l.starts_with("可清理") && l.ends_with(r"free\target")),
        "{out}"
    );
    assert!(
        out.contains("无法打开构建锁") && !out.contains("构建锁占用"),
        "{out}"
    );
    let after = env.dry_run()?;
    assert!(
        after.status.success() && text(&after).0.contains("可清理 2 个"),
        "{after:?}"
    );
    assert_eq!(tree_state(&root)?, before);
    assert!(!history_files(&env.root().join("local"))?);
    Ok(())
}

#[test]
fn real_cargo_build_blocks_the_candidate_until_release() -> TestResult {
    let env = Env::new()?;
    let project = env.root().join("projects/live");
    cargo_build::while_building(env.root(), &project, || {
        age_tree(&project)?;
        let before = tree_state(&project)?;
        let output = env.dry_run()?;
        let (out, err) = text(&output);
        assert_eq!(output.status.code(), Some(0), "{out}{err}");
        assert!(
            out.contains("跳过(构建锁占用)")
                && out.contains("可清理 0 个")
                && out.contains("预计可释放 0 B"),
            "{out}"
        );
        assert_eq!(tree_state(&project)?, before);
        Ok(())
    })?;
    age_tree(&project)?;
    let output = env.dry_run()?;
    let (out, err) = text(&output);
    assert_eq!(output.status.code(), Some(0), "{out}{err}");
    assert!(out.contains("候选 1 个 | 可清理 1 个"), "{out}");
    assert!(!history_files(&env.root().join("local"))?);
    Ok(())
}

#[test]
fn cross_project_closed_suggestions_block_nested_licenses() -> TestResult {
    let env = Env::new()?;
    let root = env.root().join("projects");
    cargo_project(&root.join("sbt/Project"))?;
    fs::write(root.join("sbt/build.sbt"), b"")?;
    cargo_project(&root.join("sbt/Project/target/nested"))?;
    let android = root.join("node/android");
    fs::create_dir_all(root.join("node/ios"))?;
    fs::create_dir_all(android.join("build"))?;
    fs::write(root.join("node/package.json"), b"{}")?;
    fs::write(android.join("CMakeLists.txt"), b"")?;
    fs::write(
        android.join("build/CMakeCache.txt"),
        format!("CMAKE_HOME_DIRECTORY:INTERNAL={}", slash(&android)),
    )?;
    age_tree(&root)?;
    let before = tree_state(&root)?;
    let output = env.dry_run()?;
    let (out, err) = text(&output);
    assert_eq!(output.status.code(), Some(0), "{out}{err}");
    let out = out.replace('\\', "/").to_lowercase();
    assert!(out.contains("候选 1 个 | 可清理 1 个"), "{out}");
    assert!(
        out.lines()
            .any(|l| l.starts_with("可清理") && l.ends_with("target/nested/target")),
        "{out}"
    );
    for target in ["sbt/project/target", "node/android/build"] {
        assert!(
            out.lines()
                .any(|l| l.contains("[未许可]") && l.contains(target)),
            "{out}"
        );
    }
    assert_eq!(tree_state(&root)?, before);
    Ok(())
}

#[test]
fn real_run_preserves_internal_junction_and_sentinel() -> TestResult {
    let env = Env::new()?;
    let demo = env.root().join("projects/demo");
    cargo_project(&demo)?;
    let sentinel = env.sentinel()?;
    make_junction(&demo.join("target/cache"), &sentinel)?;
    age_tree(&demo)?;
    let before = sentinel_state(&sentinel)?;

    let output = env.run(&["run"])?;
    let (out, err) = text(&output);
    assert_eq!(output.status.code(), Some(0), "{out}{err}");
    assert!(!demo.join("target/debug/a.bin").exists());
    assert!(demo.join("target/cache").exists(), "Junction 入口须保留");
    assert_eq!(sentinel_state(&sentinel)?, before, "哨兵内容不得改动");

    let hist_out = env.run(&["history", "--all", "--json"])?;
    let (hout, herr) = text(&hist_out);
    assert_eq!(hist_out.status.code(), Some(0), "{hout}{herr}");
    assert!(hout.contains("\"cleaned\""), "{hout}");
    Ok(())
}

#[test]
fn real_run_clears_single_link_readonly_and_preserves_multi_link_readonly() -> TestResult {
    let env = Env::new()?;
    let single = env.root().join("projects/single");
    cargo_project(&single)?;
    let ro = single.join("target/debug/ro.bin");
    fs::write(&ro, b"single-ro")?;
    let mut ro_perm = fs::metadata(&ro)?.permissions();
    ro_perm.set_readonly(true);
    fs::set_permissions(&ro, ro_perm)?;

    let shared = env.root().join("projects/shared");
    cargo_project(&shared)?;
    let keep = env.root().join("sentinel/keep_ro.bin");
    fs::write(&keep, b"shared-ro-payload")?;
    let shared_link = shared.join("target/debug/shared.bin");
    fs::hard_link(&keep, &shared_link)?;
    let mut shared_perm = fs::metadata(&keep)?.permissions();
    shared_perm.set_readonly(true);
    fs::set_permissions(&keep, shared_perm)?;

    age_tree(&env.root().join("projects"))?;

    let output = env.run(&["run"])?;
    let (out, err) = text(&output);
    let keep_still_ro = fs::metadata(&keep)?.permissions().readonly();
    let hist = env.run(&["history", "--all", "--json"])?;
    let (hout, herr) = text(&hist);
    clear_readonly_for_cleanup(&keep);

    assert_eq!(output.status.code(), Some(0), "{out}{err}");
    assert_eq!(hist.status.code(), Some(0), "{hout}{herr}");
    assert!(
        hout.contains("\"deleted\"") && hout.contains("\"cleaned\""),
        "{hout}"
    );
    assert!(!single.join("target").exists(), "单链接只读文件须重试删除");
    assert!(
        keep.exists() && shared_link.exists(),
        "多硬链接只读文件须选择性保留"
    );
    assert!(keep_still_ro, "多硬链接另一入口的只读属性不得被清除");
    Ok(())
}

#[test]
fn real_run_sharing_violation_keeps_readonly_attribute() -> TestResult {
    let env = Env::new()?;
    let busy = env.root().join("projects/busy");
    cargo_project(&busy)?;
    let locked = busy.join("target/debug/locked.bin");
    fs::write(&locked, b"held")?;
    let mut perm = fs::metadata(&locked)?.permissions();
    perm.set_readonly(true);
    fs::set_permissions(&locked, perm)?;
    age_tree(&busy)?;

    let guard = OpenOptions::new().read(true).share_mode(0).open(&locked)?;

    let output = env.run(&["run"])?;
    let (out, err) = text(&output);
    let still_ro = fs::metadata(&locked)?.permissions().readonly();
    drop(guard);
    clear_readonly_for_cleanup(&locked);

    assert_eq!(output.status.code(), Some(2), "{out}{err}");
    assert!(locked.exists());
    assert!(still_ro, "共享冲突不得清除只读属性");
    Ok(())
}

#[test]
fn real_run_cargo_build_lock_records_skipped_locked() -> TestResult {
    let env = Env::new()?;
    let project = env.root().join("projects/live");
    cargo_build::while_building(env.root(), &project, || {
        age_tree(&project)?;
        let before = tree_state(&project)?;
        let output = env.run(&["run"])?;
        let (out, err) = text(&output);
        assert_eq!(output.status.code(), Some(0), "{out}{err}");
        assert_eq!(tree_state(&project)?, before);
        Ok(())
    })?;
    let hist = env.run(&["history", "--all", "--json"])?;
    let (hout, herr) = text(&hist);
    assert_eq!(hist.status.code(), Some(0), "{hout}{herr}");
    assert!(hout.contains("\"skipped_locked\""), "{hout}");
    Ok(())
}

#[test]
fn real_run_long_unicode_path_and_shared_hardlink_accounting() -> TestResult {
    let env = Env::new()?;
    let a = env.root().join("projects/hl_a");
    let b = env.root().join("projects/hl_b");
    cargo_project(&a)?;
    cargo_project(&b)?;

    let seg = "中文子目录名很长很长用于超过两百六";
    let mut deep = a.join("target/debug/deps");
    for _ in 0..8 {
        deep = deep.join(seg);
    }
    fs::create_dir_all(&deep)?;
    fs::write(deep.join("deep.bin"), vec![b'd'; 4096])?;

    let shared_len = 524_288usize;
    let sa = a.join("target/debug/shared_win.bin");
    let sb = b.join("target/debug/shared_win.bin");
    fs::write(&sa, vec![b's'; shared_len])?;
    fs::hard_link(&sa, &sb)?;
    age_tree(&env.root().join("projects"))?;

    let output = env.run(&["run"])?;
    let (out, err) = text(&output);
    assert_eq!(output.status.code(), Some(0), "{out}{err}");
    assert!(!a.join("target").exists());
    assert!(!b.join("target").exists());

    let hist = env.run(&["history", "--all", "--json"])?;
    let (hout, herr) = text(&hist);
    assert_eq!(hist.status.code(), Some(0), "{hout}{herr}");
    let parsed: serde_json::Value = serde_json::from_str(&hout)?;
    let expected_total = (64 * 1024 * 2 + 4096 + shared_len) as u64;
    assert_eq!(
        parsed["summary"]["reclaimed_bytes"].as_u64(),
        Some(expected_total),
        "{parsed}"
    );
    Ok(())
}

#[expect(clippy::permissions_set_readonly_false)]
fn clear_readonly_for_cleanup(path: &Path) {
    if let Ok(meta) = fs::metadata(path) {
        let mut perm = meta.permissions();
        perm.set_readonly(false);
        let _ = fs::set_permissions(path, perm);
    }
}

#[test]
fn daemon_rejects_empty_config_on_startup_without_side_effects() -> TestResult {
    let env = Env::new()?;
    let config = env.root().join("config.toml");
    fs::write(
        &config,
        format!(
            "scan_roots = []\n[logging]\nlog_dir = \"{}\"\n",
            slash(&env.root().join("logs"))
        ),
    )?;
    for args in [vec!["daemon", "--dry-run"], vec!["daemon"]] {
        let output = Command::new(env!("CARGO_BIN_EXE_dustoff"))
            .env("USERPROFILE", env.root().join("home"))
            .env("LOCALAPPDATA", env.root().join("local"))
            .env("APPDATA", env.root().join("local"))
            .arg("-c")
            .arg(&config)
            .args(&args)
            .current_dir(env.root())
            .output()?;
        let (out, err) = text(&output);
        assert_eq!(output.status.code(), Some(1), "{args:?}: {out}{err}");
        assert!(err.contains("ERROR"), "{err}");
    }
    assert!(!env.root().join("logs").exists());
    assert!(!history_files(&env.root().join("local"))?);
    Ok(())
}

#[test]
fn daemon_runs_immediately_releases_locks_and_reloads_on_ntfs() -> TestResult {
    use std::process::Stdio;
    let env = Env::new()?;
    let p1 = env.root().join("projects/p1");
    cargo_project(&p1)?;
    age_tree(&p1)?;

    let config = env.root().join("config.toml");
    let cfg_body = format!(
        "scan_roots = [\"{}\"]\ncheck_interval = \"250ms\"\ndefault_idle_time = \"72h\"\n[logging]\nlog_dir = \"{}\"\n",
        slash(&env.root().join("projects")),
        slash(&env.root().join("logs"))
    );
    fs::write(&config, &cfg_body)?;

    let mut child = Command::new(env!("CARGO_BIN_EXE_dustoff"))
        .env("USERPROFILE", env.root().join("home"))
        .env("LOCALAPPDATA", env.root().join("local"))
        .env("APPDATA", env.root().join("local"))
        .arg("-c")
        .arg(&config)
        .arg("daemon")
        .current_dir(env.root())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;

    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while std::time::Instant::now() < deadline && p1.join("target").exists() {
        std::thread::sleep(Duration::from_millis(50));
    }
    let deleted_first = !p1.join("target").exists();

    // 写入非法配置再放置新候选，确认暂停清理；随后恢复合法配置确认重载生效。
    fs::write(&config, "invalid = [toml")?;
    let p2 = env.root().join("projects/p2");
    cargo_project(&p2)?;
    age_tree(&p2)?;
    std::thread::sleep(Duration::from_millis(800));
    let paused_on_invalid = p2.join("target").exists();

    fs::write(&config, &cfg_body)?;
    let deadline2 = std::time::Instant::now() + Duration::from_secs(10);
    while std::time::Instant::now() < deadline2 && p2.join("target").exists() {
        std::thread::sleep(Duration::from_millis(50));
    }
    let recovered_second = !p2.join("target").exists();

    let _ = child.kill();
    let _ = child.wait();

    assert!(deleted_first, "Windows daemon 启动首轮应立即清理 p1");
    assert!(paused_on_invalid, "配置重载失败时不得使用旧配置清理 p2");
    assert!(recovered_second, "恢复合法配置后下一轮应重载并清理 p2");
    Ok(())
}
