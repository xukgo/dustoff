//! 进程级排他锁（单实例锁、日志目录锁）。
//!
//! 使用标准库 `File::try_lock` 的非阻塞排他锁。锁文件只在必要时创建，从不截断、
//! 删除或跟随链接；释放即关闭句柄。

use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use crate::platform::{self, FileIdentity};

/// 已取得的锁。Drop 时关闭句柄并释放锁。
#[derive(Debug)]
pub struct LockGuard {
    _file: File,
}

/// 获取结果：取得锁，或确认被其他句柄占用（正常竞争）。
#[derive(Debug)]
pub enum Acquire {
    Held(LockGuard),
    Busy,
}

#[derive(Debug, thiserror::Error)]
pub enum LockError {
    #[error("无法创建目录 {path}: {source}")]
    Dir {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("锁文件位置不安全 {path}: {reason}")]
    Unsafe { path: PathBuf, reason: String },
    #[error("锁文件操作失败 {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// 在 `dir` 下取得名为 `file_name` 的非阻塞排他锁。
///
/// 拒绝目录本身为链接、锁路径为非普通文件或与打开对象身份不一致的情况。
pub fn acquire_exclusive(dir: &Path, file_name: &str) -> Result<Acquire, LockError> {
    fs::create_dir_all(dir).map_err(|source| LockError::Dir {
        path: dir.to_path_buf(),
        source,
    })?;
    let dir_meta = fs::symlink_metadata(dir).map_err(|source| LockError::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return Err(LockError::Unsafe {
            path: dir.to_path_buf(),
            reason: "锁目录不是普通目录（为链接或其他类型）".into(),
        });
    }

    let path = dir.join(file_name);
    let before: Option<FileIdentity> = match platform::symlink_meta_opt(&path) {
        Ok(None) => None,
        Ok(Some(meta)) if meta.is_file() => Some(identity_of(platform::identity_at(&path), &path)?),
        Ok(Some(_)) => {
            return Err(LockError::Unsafe {
                path,
                reason: "锁路径已存在但不是普通文件".into(),
            });
        }
        Err(source) => return Err(LockError::Io { path, source }),
    };

    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    let file = platform::open_no_follow(&path, options).map_err(|source| LockError::Io {
        path: path.clone(),
        source,
    })?;

    let opened = file.metadata().map_err(|source| LockError::Io {
        path: path.clone(),
        source,
    })?;
    if !opened.is_file() {
        return Err(LockError::Unsafe {
            path,
            reason: "打开的对象不是普通文件".into(),
        });
    }
    let opened_id = identity_of(platform::identity_of_file(&file), &path)?;
    if let Some(expected) = before
        && expected != opened_id
    {
        return Err(LockError::Unsafe {
            path,
            reason: "锁文件在打开前后被替换".into(),
        });
    }

    match file.try_lock() {
        Ok(()) => Ok(Acquire::Held(LockGuard { _file: file })),
        Err(std::fs::TryLockError::WouldBlock) => Ok(Acquire::Busy),
        Err(std::fs::TryLockError::Error(source)) => Err(LockError::Io { path, source }),
    }
}

fn identity_of(result: io::Result<FileIdentity>, path: &Path) -> Result<FileIdentity, LockError> {
    result.map_err(|err| LockError::Unsafe {
        path: path.to_path_buf(),
        reason: format!("无法核验文件身份: {err}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_holder_sees_busy_and_releases_on_drop() -> Result<(), LockError> {
        let dir = tempfile::tempdir().map_err(|source| LockError::Dir {
            path: PathBuf::from("tmp"),
            source,
        })?;
        let first = acquire_exclusive(dir.path(), "x.lock")?;
        assert!(matches!(first, Acquire::Held(_)));
        assert!(matches!(
            acquire_exclusive(dir.path(), "x.lock")?,
            Acquire::Busy
        ));
        drop(first);
        assert!(matches!(
            acquire_exclusive(dir.path(), "x.lock")?,
            Acquire::Held(_)
        ));
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn lock_path_that_is_a_symlink_is_refused() -> Result<(), LockError> {
        let dir = tempfile::tempdir().map_err(|source| LockError::Dir {
            path: PathBuf::from("tmp"),
            source,
        })?;
        let victim = dir.path().join("victim");
        fs::write(&victim, b"keep").map_err(|source| LockError::Io {
            path: victim.clone(),
            source,
        })?;
        std::os::unix::fs::symlink(&victim, dir.path().join("x.lock")).map_err(|source| {
            LockError::Io {
                path: dir.path().join("x.lock"),
                source,
            }
        })?;
        let result = acquire_exclusive(dir.path(), "x.lock");
        assert!(matches!(
            result,
            Err(LockError::Io { .. } | LockError::Unsafe { .. })
        ));
        assert_eq!(
            fs::read(&victim).map_err(|source| LockError::Io {
                path: victim.clone(),
                source
            })?,
            b"keep"
        );
        Ok(())
    }
}
