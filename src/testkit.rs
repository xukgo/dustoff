//! 单元测试共用的夹具：合成配置快照、项目目录与合成挂载快照。仅 Linux 的测试编译。

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::config::{ConfigError, Snapshot};
use crate::discovery::{self, DiscoveryReport};
use crate::mounts::MountView;
use crate::platform;
use crate::shield::{Admitted, Guard};

pub type TestResult = Result<(), Box<dyn std::error::Error>>;

/// 以给定扫描根与排除路径构造配置快照（不读取文件系统）。
pub fn snapshot(roots: &[&Path], excludes: &[&Path]) -> Result<Snapshot, ConfigError> {
    let list = |items: &[&Path]| {
        items
            .iter()
            .map(|path| format!("\"{}\"", path.display()))
            .collect::<Vec<_>>()
            .join(", ")
    };
    crate::config::parse_snapshot(
        &format!(
            "scan_roots = [{}]\nexclude_paths = [{}]\ndefault_idle_time = \"72h\"\n",
            list(roots),
            list(excludes)
        ),
        PathBuf::from("/c/config.toml"),
        Some(Path::new("/h")),
        PathBuf::from("/d"),
    )
}

/// `dir/{Cargo.toml,target/debug/{.cargo-lock,deps/blob}}`，全部回拨 10 天。
pub fn project(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir.join("target/debug/deps"))?;
    fs::write(dir.join("Cargo.toml"), "[package]\nname = \"demo\"\n")?;
    fs::write(dir.join("target/debug/.cargo-lock"), b"")?;
    fs::write(dir.join("target/debug/deps/blob"), b"123456")?;
    let old = SystemTime::now() - Duration::from_secs(10 * 86_400);
    for part in [
        "target/debug/deps/blob",
        "target/debug/deps",
        "target/debug/.cargo-lock",
        "target/debug",
        "target",
        "Cargo.toml",
        "",
    ] {
        File::open(dir.join(part))?.set_modified(old)?;
    }
    Ok(())
}

/// 合成快照：`/` 的挂载 ID 取 `anchor` 的真实挂载 ID（与实际观察一致），再追加 `extra` 行。
pub fn view(anchor: &Path, extra: &str) -> Result<MountView, String> {
    let id = platform::mount_id(anchor).map_err(|err| err.to_string())?;
    MountView::parse(format!("{id} 0 9:9 / / rw - ext4 x rw\n{extra}").as_bytes())
}

/// 与编排层 `scan_round` 的顺序一致：配置准入、取得（合成）挂载快照并准备保护依据。
pub fn prepare(snap: &Snapshot, view: Result<MountView, String>) -> Result<Guard<'_>, String> {
    let admitted = Admitted::admit(snap).map_err(|err| format!("{err:?}"))?;
    Ok(admitted.prepare(&view?))
}

/// 准备保护依据并发现。
pub fn run(snap: &Snapshot, view: Result<MountView, String>) -> Result<DiscoveryReport, String> {
    Ok(discovery::discover(&prepare(snap, view)?))
}

/// 一行合成的绑定挂载记录：同设备（与 [`view`] 的根挂载一致），挂载根为 `source` 的文件系统内路径，
/// 挂载在 `anchor` 所在的根挂载之下的 `point`。`source` 须是不经其他挂载到达的真实路径（合成根挂载的根为 `/`）。
pub fn bind(anchor: &Path, id: u32, source: &Path, point: &Path) -> String {
    let parent = platform::mount_id(anchor)
        .map(|id| id.to_string())
        .unwrap_or_default();
    format!(
        "{id} {parent} 9:9 {} {} rw - ext4 x rw\n",
        source.display(),
        point.display()
    )
}
