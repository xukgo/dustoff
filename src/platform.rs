//! 平台访问边界：文件身份、挂载身份、不跟随链接的打开与锁探测。
//!
//! 本模块只返回观察结果，不解释任何清理策略。无法在当前平台取得的能力返回
//! [`PlatformError::Unsupported`]，调用方必须按“无法判定”处理（fail closed）。

use std::fs::{self, File, Metadata, OpenOptions, TryLockError};
use std::io;
use std::path::Path;

/// 文件对象身份（设备号与 inode），用于跨复核时点比较同一对象。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FileIdentity {
    pub dev: u64,
    pub ino: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum PlatformError {
    /// 仅非 Linux 平台会返回此错误；调用方按“无法判定”处理。
    #[cfg(not(target_os = "linux"))]
    #[error("当前平台尚未核验该能力: {0}")]
    Unsupported(&'static str),
    #[cfg(target_os = "linux")]
    #[error("内核未返回挂载 ID")]
    MountIdUnavailable,
    #[error("系统调用失败: {0}")]
    Io(#[from] io::Error),
}

/// 从元数据取得对象身份。
#[cfg(unix)]
pub fn identity(meta: &Metadata) -> Result<FileIdentity, PlatformError> {
    use std::os::unix::fs::MetadataExt;
    Ok(FileIdentity {
        dev: meta.dev(),
        ino: meta.ino(),
    })
}

/// Windows 的文件身份尚未接通（见 docs/state.md 的平台资格缺口），一律无法核验。
#[cfg(not(unix))]
pub fn identity(_meta: &Metadata) -> Result<FileIdentity, PlatformError> {
    Err(PlatformError::Unsupported("文件身份核验"))
}

/// 硬链接计数；无法读取时返回错误，不得视为单链接。
#[cfg(unix)]
pub fn link_count(meta: &Metadata) -> Result<u64, PlatformError> {
    use std::os::unix::fs::MetadataExt;
    Ok(meta.nlink())
}

#[cfg(not(unix))]
pub fn link_count(_meta: &Metadata) -> Result<u64, PlatformError> {
    Err(PlatformError::Unsupported("硬链接计数"))
}

/// 目录所在挂载实例的 ID（Linux `statx` 的 `STATX_MNT_ID`，不跟随链接）。
#[cfg(target_os = "linux")]
pub fn mount_id(path: &Path) -> Result<u64, PlatformError> {
    use rustix::fs::{AtFlags, CWD, StatxFlags, statx};
    let st =
        statx(CWD, path, AtFlags::SYMLINK_NOFOLLOW, StatxFlags::MNT_ID).map_err(io::Error::from)?;
    if st.stx_mask & StatxFlags::MNT_ID.bits() == 0 {
        return Err(PlatformError::MountIdUnavailable);
    }
    Ok(st.stx_mnt_id)
}

#[cfg(not(target_os = "linux"))]
pub fn mount_id(_path: &Path) -> Result<u64, PlatformError> {
    Err(PlatformError::Unsupported("挂载身份核验"))
}

/// 以不跟随最终链接的方式打开普通文件；Linux 使用 `O_NOFOLLOW`，其他平台
/// 由调用方在打开后再次核验身份。
pub fn open_no_follow(path: &Path, options: OpenOptions) -> io::Result<File> {
    #[cfg(target_os = "linux")]
    let options = {
        use std::os::unix::fs::OpenOptionsExt;
        let mut options = options;
        options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
        options
    };
    options.open(path)
}

/// 锁探测结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockProbe {
    /// 锁空闲；探测已立即释放，不改变锁文件内容。
    Free,
    /// 其他句柄持有排他锁。
    Busy,
}

/// 非阻塞探测排他锁。仅获取后立即释放，不创建或改写锁文件。
pub fn probe_exclusive(file: &File) -> io::Result<LockProbe> {
    match file.try_lock() {
        Ok(()) => {
            file.unlock()?;
            Ok(LockProbe::Free)
        }
        Err(TryLockError::WouldBlock) => Ok(LockProbe::Busy),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

/// 读取元数据但不跟随链接；路径不存在返回 `Ok(None)`。
pub fn symlink_meta_opt(path: &Path) -> io::Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}
