#![cfg(windows)]
//! Windows 原生条件测试：Junction 与重解析点边界（docs/design/cleanup-safety.md#windows-内部-junction）。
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

type TestResult = Result<(), Box<dyn std::error::Error>>;

const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
const FILE_WRITE_ATTRIBUTES: u32 = 0x0100;

fn slash(path: &Path) -> String {
    path.display().to_string().replace('\\', "/")
}

fn make_junction(link: &Path, target: &Path) -> io::Result<()> {
    let output = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()?;
    if output.status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "mklink /J 失败: {}",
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
            .args(["run", "--dry-run"])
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
                    Some(fs::read(&path)?)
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
/// 观察值验证同一条公共路径）。用例仅通过目标静态检查，未在原生 Windows 运行。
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
