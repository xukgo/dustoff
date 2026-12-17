//! 端到端测试共用的沙箱与进程辅助函数。所有路径均位于临时目录。

//! CLI 端到端测试：`run --dry-run` 的真实进程行为。
//!
//! 每个用例在独立的临时沙箱中运行，子进程的 HOME 与 XDG_CONFIG_HOME 均指向沙箱，
//! 绝不触碰真实用户目录。跨进程锁用 `flock(1)` 在独立 shell 中持有，通过就绪信号同步，
//! 不依赖固定 sleep。
//!
//! 文件身份、挂载与链接语义依赖 Linux 原生行为，相关用例仅在 Linux 上编译运行。

use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, SystemTime};

pub type TestResult = Result<(), Box<dyn std::error::Error>>;

pub struct Sandbox {
    dir: tempfile::TempDir,
}

impl Sandbox {
    pub fn new() -> io::Result<Self> {
        let dir = tempfile::tempdir()?;
        fs::create_dir_all(dir.path().join("home"))?;
        fs::create_dir_all(dir.path().join("conf"))?;
        fs::create_dir_all(dir.path().join("projects"))?;
        Ok(Self { dir })
    }

    pub fn root(&self) -> &Path {
        self.dir.path()
    }

    pub fn home(&self) -> PathBuf {
        self.root().join("home")
    }

    pub fn projects(&self) -> PathBuf {
        self.root().join("projects")
    }

    pub fn config(&self) -> PathBuf {
        self.root().join("conf").join("config.toml")
    }

    pub fn log_dir(&self) -> PathBuf {
        self.root().join("logs")
    }

    /// 写入配置。`{root}` 占位符替换为沙箱根目录的绝对路径。
    pub fn write_config(&self, body: &str) -> io::Result<()> {
        let text = body.replace("{root}", &self.root().display().to_string());
        fs::write(self.config(), text)
    }

    pub fn default_config_body(&self) -> String {
        String::from(
            "scan_roots = [\"{root}/projects\"]\ndefault_idle_time = \"72h\"\n[logging]\nlog_dir = \"{root}/logs\"\n",
        )
    }

    pub fn dustoff(&self, args: &[&str]) -> io::Result<Output> {
        Command::new(env!("CARGO_BIN_EXE_dustoff"))
            .env("HOME", self.home())
            .env("XDG_CONFIG_HOME", self.home().join(".config"))
            .arg("-c")
            .arg(self.config())
            .args(args)
            .current_dir(self.root())
            .output()
    }

    pub fn dry_run(&self) -> io::Result<Output> {
        self.dustoff(&["run", "--dry-run"])
    }
}

pub fn text(output: &Output) -> (String, String) {
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

pub fn code(output: &Output) -> i32 {
    output.status.code().unwrap_or(-1)
}

/// 候选表中包含 `needle` 的那一行（状态列在前）。路径列在最后，不含尾随空格。
pub fn candidate_row<'a>(stdout: &'a str, needle: &str) -> Option<&'a str> {
    const STATUS: [&str; 4] = ["可清理", "选择性清理", "跳过(", "故障"];
    stdout
        .lines()
        .find(|line| STATUS.iter().any(|status| line.starts_with(status)) && line.contains(needle))
}

/// 把目录树中的所有条目（含链接本身）的修改时间设为 `days` 天前。目录最后设置。
pub fn age_tree(root: &Path, days: u64) -> io::Result<()> {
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

pub fn collect(dir: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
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
pub fn snapshot(root: &Path) -> io::Result<Vec<String>> {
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
pub fn build_expired_projects(sandbox: &Sandbox) -> io::Result<()> {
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
pub struct HeldLock {
    pub child: Child,
}

impl HeldLock {
    pub fn acquire(path: &Path) -> io::Result<Self> {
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
