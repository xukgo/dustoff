//! 平台访问边界：文件身份、挂载身份、链接类别、不跟随链接的打开与锁探测。
//!
//! 本模块返回观察与操作结果，不解释清理策略。
//!
//! - Linux / Unix：身份来自 `lstat` 的设备号与 inode；挂载身份来自 `statx` 的挂载 ID。
//! - Windows：身份来自句柄的卷序列号与文件索引（`GetFileInformationByHandle`）；链接类别来自
//!   reparse tag（符号链接与挂载点/Junction 区分）；挂载身份以卷序列号近似（卷挂载点与 Junction 另由链接类别识别）。
//!
//! 无法在当前平台核验的能力返回错误，调用方必须按“无法判定”处理（fail closed）。

pub mod checked_file;
pub mod delete;

use std::fs::{self, File, Metadata, OpenOptions, TryLockError};
use std::io;
use std::path::Path;

/// 文件对象身份。Unix 为（设备号，inode）；Windows 为（卷序列号，文件索引）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FileIdentity {
    pub dev: u64,
    pub ino: u64,
}

/// 链接类别：仅对链接对象有意义。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkKind {
    /// 符号链接：可作为叶子解除，不得跟随。
    Symlink,
    /// 挂载点或 Junction：入口须保留，不得进入或计量。仅 Windows 的 reparse 标签产生。
    #[cfg_attr(
        not(windows),
        allow(dead_code, reason = "挂载点入口只由 Windows reparse 标签产生")
    )]
    MountPoint,
}

#[derive(Debug, thiserror::Error)]
pub enum PlatformError {
    #[cfg(not(any(unix, windows)))]
    #[error("当前平台尚未核验该能力: {0}")]
    Unsupported(&'static str),
    #[cfg(target_os = "linux")]
    #[error("内核未返回挂载 ID")]
    MountIdUnavailable,
    #[error("系统调用失败: {0}")]
    Io(#[from] io::Error),
}

// ---------------------------------------------------------------------------
// Unix（含 Linux）
// ---------------------------------------------------------------------------

#[cfg(unix)]
fn unix_identity(meta: &Metadata) -> FileIdentity {
    use std::os::unix::fs::MetadataExt;
    FileIdentity {
        dev: meta.dev(),
        ino: meta.ino(),
    }
}

/// 文件属性中的 reparse 位（`FILE_ATTRIBUTE_REPARSE_POINT`）。纯函数判定用，各平台均可测试。
#[cfg(any(windows, test))]
const ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

/// 带 reparse 属性、却没有被标准库报告为链接的对象是无法识别的重解析点。
///
/// Windows 标准库（1.90.0、1.94.0 均核对源码）只把 reparse tag 带 name‑surrogate 位（0x20000000）的对象
/// 报告为 `is_symlink()`：符号链接、Junction、卷挂载点属于此类，由 [`link_kind_at`] 进一步区分。
/// 其余重解析点（云文件占位符、去重、AppExecLink 等）会被报告为普通目录或文件，
/// 不得按普通对象进入或计量，必须单独拦截（docs/design/cleanup-safety.md#windows-内部-junction）。
#[cfg(any(windows, test))]
pub fn reparse_is_unrecognized(attributes: u32, reported_as_link: bool) -> bool {
    attributes & ATTRIBUTE_REPARSE_POINT != 0 && !reported_as_link
}

/// 元数据是否属于无法识别的重解析点。非 Windows 平台没有这一类对象。
#[cfg(windows)]
pub fn unrecognized_reparse(meta: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    reparse_is_unrecognized(meta.file_attributes(), meta.file_type().is_symlink())
}

#[cfg(not(windows))]
pub fn unrecognized_reparse(_meta: &Metadata) -> bool {
    false
}

/// 不跟随末端链接的身份（对象本身）。
#[cfg(unix)]
pub fn identity_at(path: &Path) -> io::Result<FileIdentity> {
    fs::symlink_metadata(path).map(|meta| unix_identity(&meta))
}

/// 跟随链接后的目标身份（用于排除与准入的别名比较）。
#[cfg(unix)]
pub fn identity_resolved(path: &Path) -> io::Result<FileIdentity> {
    fs::metadata(path).map(|meta| unix_identity(&meta))
}

#[cfg(unix)]
pub fn identity_of_file(file: &File) -> io::Result<FileIdentity> {
    file.metadata().map(|meta| unix_identity(&meta))
}

#[cfg(unix)]
pub fn link_count_at(path: &Path) -> io::Result<u64> {
    use std::os::unix::fs::MetadataExt;
    fs::symlink_metadata(path).map(|meta| meta.nlink())
}

#[cfg(unix)]
pub fn link_count_of_file(file: &File) -> io::Result<u64> {
    use std::os::unix::fs::MetadataExt;
    file.metadata().map(|meta| meta.nlink())
}

/// 链接类别：Unix 仅有符号链接，按不跟随的元数据判定；挂载边界由 `mount_id` 判定，不属于链接入口。
#[cfg(unix)]
pub fn link_kind_at(path: &Path) -> io::Result<Option<LinkKind>> {
    let meta = std::fs::symlink_metadata(path)?;
    Ok(meta.file_type().is_symlink().then_some(LinkKind::Symlink))
}

/// 以不跟随最终链接的方式打开普通文件（Linux 使用 `O_NOFOLLOW`）。
#[cfg(unix)]
pub fn open_no_follow(path: &Path, options: OpenOptions) -> io::Result<File> {
    #[cfg(target_os = "linux")]
    let options = {
        use std::os::unix::fs::OpenOptionsExt;
        let mut options = options;
        // NONBLOCK：类型在检查与打开之间被替换为 FIFO 时，打开不会挂起；随后由句柄核验类型。
        options.custom_flags(
            (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32,
        );
        options
    };
    options.open(path)
}

/// 以只读方式打开普通文件供读取（配置与证据等小型文件）。
///
/// 先拒绝已知的非普通对象（FIFO、设备、目录等），避免阻塞；再以非阻塞方式打开，
/// 并核验句柄确为普通文件，覆盖检查与打开之间的类型替换。
pub fn open_regular_read(path: &Path) -> io::Result<File> {
    if !fs::metadata(path)?.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "不是普通文件"));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(target_os = "linux")]
    let options = {
        use std::os::unix::fs::OpenOptionsExt;
        let mut options = options;
        options.custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32);
        options
    };
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "打开后不是普通文件",
        ));
    }
    Ok(file)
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

#[cfg(all(unix, not(target_os = "linux")))]
pub fn mount_id(_path: &Path) -> Result<u64, PlatformError> {
    Err(PlatformError::Io(io::Error::new(
        io::ErrorKind::Unsupported,
        "挂载身份核验仅在 Linux 与 Windows 上实现",
    )))
}

/// 从 `offset` 起精确读取 `buf.len()` 字节，不依赖当前文件位置：
/// Unix 用 `pread`，不移动文件位置；Windows 用 `seek_read`（会移动文件位置），但以追加方式打开的句柄，
/// 写入始终落在文件末尾，不受文件位置影响（标准库 `append(true)` 只申请 `FILE_APPEND_DATA`，未在原生环境验证）。
#[cfg(unix)]
pub fn read_exact_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<()> {
    use std::os::unix::fs::FileExt;
    file.read_exact_at(buf, offset)
}

#[cfg(windows)]
pub fn read_exact_at(file: &File, mut buf: &mut [u8], mut offset: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        match file.seek_read(buf, offset) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(count) => {
                buf = &mut buf[count..];
                offset += u64::try_from(count).map_err(io::Error::other)?;
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

/// 以操作系统随机源填满缓冲（Linux `getrandom` 系统调用，Windows `BCryptGenRandom` 系统首选 RNG）。
///
/// 失败即返回错误，不提供任何回退（时间、进程号等可预测来源不得用作归属令牌）。
#[cfg(target_os = "linux")]
pub fn random_bytes(buf: &mut [u8]) -> io::Result<()> {
    use rustix::io::Errno;
    use rustix::rand::{GetRandomFlags, getrandom};
    let mut filled = 0;
    while filled < buf.len() {
        match getrandom(&mut buf[filled..], GetRandomFlags::empty()) {
            Ok(0) => return Err(io::Error::other("系统随机源返回 0 字节")),
            Ok(count) => filled += count,
            Err(Errno::INTR) => {}
            Err(errno) => return Err(io::Error::from(errno)),
        }
    }
    Ok(())
}

/// 其余 Unix 平台尚未核验可靠随机源，按无法判定处理。
#[cfg(all(unix, not(target_os = "linux")))]
pub fn random_bytes(_buf: &mut [u8]) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "可靠随机源仅在 Linux 与 Windows 上实现",
    ))
}

// ---------------------------------------------------------------------------
// Windows
// ---------------------------------------------------------------------------

#[cfg(windows)]
#[expect(
    unsafe_code,
    reason = "Windows 句柄查询、随机源与禁止覆盖的清单发布使用 Win32 FFI，见各调用的 SAFETY 注释"
)]
mod windows_ffi {
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use std::path::Path;

    use windows_sys::Win32::Foundation::{FILETIME, HANDLE};
    use windows_sys::Win32::Security::Cryptography::{
        BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_TAG_INFO, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FileAttributeTagInfo,
        GetFileInformationByHandle, GetFileInformationByHandleEx, MoveFileExW,
    };
    use windows_sys::Win32::System::SystemServices::{
        IO_REPARSE_TAG_MOUNT_POINT, IO_REPARSE_TAG_SYMLINK,
    };

    use super::{FileIdentity, LinkKind};

    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

    /// 对普通路径先做 Windows 词法绝对化，再为长路径补扩展前缀。不得解析链接。
    fn wide_path(path: &Path) -> io::Result<Vec<u16>> {
        use std::os::windows::ffi::OsStrExt;
        use std::path::{Component, Prefix};

        let path = std::path::absolute(path)?;
        let mut units: Vec<u16> = path.as_os_str().encode_wide().collect();
        if units.contains(&0) {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        if units.len() >= 260
            && let Some(Component::Prefix(prefix)) = path.components().next()
        {
            match prefix.kind() {
                Prefix::Disk(_) => {
                    units.splice(..0, r"\\?\".encode_utf16());
                }
                Prefix::UNC(..) => {
                    units.splice(..2, r"\\?\UNC\".encode_utf16());
                }
                _ => {} // 已带命名空间前缀，保持原样。
            }
        }
        units.push(0);
        Ok(units)
    }

    /// 仅供日志清单首次发布。同目录重命名，不允许覆盖、跨卷复制或延迟执行。
    pub fn publish_new_manifest(tmp: &Path, target: &Path) -> io::Result<()> {
        let from = wide_path(tmp)?;
        let to = wide_path(target)?;
        // SAFETY: 两个缓冲均无内嵌 NUL、以 NUL 结尾，在同步调用返回前保持有效。
        if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// 只申请读取属性的句柄。`no_follow` 为真时打开链接本身而非其目标。
    pub fn open_attributes(path: &Path, no_follow: bool) -> io::Result<File> {
        let mut flags = FILE_FLAG_BACKUP_SEMANTICS;
        if no_follow {
            flags |= FILE_FLAG_OPEN_REPARSE_POINT;
        }
        OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .custom_flags(flags)
            .open(path)
    }

    fn zero_filetime() -> FILETIME {
        FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        }
    }

    fn information(file: &File) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
        let mut info = BY_HANDLE_FILE_INFORMATION {
            dwFileAttributes: 0,
            ftCreationTime: zero_filetime(),
            ftLastAccessTime: zero_filetime(),
            ftLastWriteTime: zero_filetime(),
            dwVolumeSerialNumber: 0,
            nFileSizeHigh: 0,
            nFileSizeLow: 0,
            nNumberOfLinks: 0,
            nFileIndexHigh: 0,
            nFileIndexLow: 0,
        };
        // SAFETY: `file` 持有有效句柄；`info` 为本地可写结构体，大小与布局由 windows-sys 生成。
        let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle() as HANDLE, &mut info) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(info)
    }

    pub fn identity_of_file(file: &File) -> io::Result<FileIdentity> {
        let info = information(file)?;
        Ok(FileIdentity {
            dev: u64::from(info.dwVolumeSerialNumber),
            ino: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
        })
    }

    pub fn link_count_of_file(file: &File) -> io::Result<u64> {
        Ok(u64::from(information(file)?.nNumberOfLinks))
    }

    /// 以系统首选 RNG 填满缓冲。`NTSTATUS` 小于 0 为失败。
    pub fn random_bytes(buf: &mut [u8]) -> io::Result<()> {
        let len = u32::try_from(buf.len()).map_err(io::Error::other)?;
        // SAFETY: 算法句柄传空并设置 BCRYPT_USE_SYSTEM_PREFERRED_RNG，这是该 API 规定的用法；
        // `buf` 为有效可写切片，`len` 为其字节数。
        let status = unsafe {
            BCryptGenRandom(
                std::ptr::null_mut(),
                buf.as_mut_ptr(),
                len,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        };
        if status < 0 {
            return Err(io::Error::other(format!(
                "BCryptGenRandom 失败，NTSTATUS {status:#x}"
            )));
        }
        Ok(())
    }

    /// 句柄对应对象是否带 reparse 属性，并给出链接类别。无法识别的 reparse tag 返回错误（fail closed）。
    pub fn link_kind_of_file(file: &File) -> io::Result<Option<LinkKind>> {
        let info = information(file)?;
        if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
            return Ok(None);
        }
        let mut tag = FILE_ATTRIBUTE_TAG_INFO {
            FileAttributes: 0,
            ReparseTag: 0,
        };
        let size = u32::try_from(std::mem::size_of::<FILE_ATTRIBUTE_TAG_INFO>())
            .map_err(io::Error::other)?;
        // SAFETY: 句柄有效；`tag` 为本地结构体，`size` 为其字节大小，与 FileAttributeTagInfo 的约定一致。
        let ok = unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle() as HANDLE,
                FileAttributeTagInfo,
                (&mut tag as *mut FILE_ATTRIBUTE_TAG_INFO).cast(),
                size,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        match tag.ReparseTag {
            IO_REPARSE_TAG_SYMLINK => Ok(Some(LinkKind::Symlink)),
            IO_REPARSE_TAG_MOUNT_POINT => Ok(Some(LinkKind::MountPoint)),
            other => Err(io::Error::other(format!(
                "无法识别的 reparse tag {other:#x}"
            ))),
        }
    }
}

#[cfg(windows)]
pub use windows_ffi::publish_new_manifest;

/// 以操作系统随机源填满缓冲，失败即返回错误，无回退。
#[cfg(windows)]
pub fn random_bytes(buf: &mut [u8]) -> io::Result<()> {
    windows_ffi::random_bytes(buf)
}

/// 不跟随末端链接的对象身份。
#[cfg(windows)]
pub fn identity_at(path: &Path) -> io::Result<FileIdentity> {
    let file = windows_ffi::open_attributes(path, true)?;
    windows_ffi::identity_of_file(&file)
}

/// 跟随链接后的目标身份。
#[cfg(windows)]
pub fn identity_resolved(path: &Path) -> io::Result<FileIdentity> {
    let file = windows_ffi::open_attributes(path, false)?;
    windows_ffi::identity_of_file(&file)
}

#[cfg(windows)]
pub fn identity_of_file(file: &File) -> io::Result<FileIdentity> {
    windows_ffi::identity_of_file(file)
}

#[cfg(windows)]
pub fn link_count_at(path: &Path) -> io::Result<u64> {
    let file = windows_ffi::open_attributes(path, true)?;
    windows_ffi::link_count_of_file(&file)
}

#[cfg(windows)]
pub fn link_count_of_file(file: &File) -> io::Result<u64> {
    windows_ffi::link_count_of_file(file)
}

/// 链接类别：对不跟随打开的句柄读取 reparse 信息。非链接返回 `None`。
#[cfg(windows)]
pub fn link_kind_at(path: &Path) -> io::Result<Option<LinkKind>> {
    let file = windows_ffi::open_attributes(path, true)?;
    windows_ffi::link_kind_of_file(&file)
}

/// Windows 上以 `OPEN_REPARSE_POINT` 打开，使链接本身暴露给调用方检查，而不是被透明跟随。
#[cfg(windows)]
pub fn open_no_follow(path: &Path, mut options: OpenOptions) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    options.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT);
    options.open(path)
}

/// Windows 挂载身份以卷序列号近似：卷挂载点与 Junction 另由 [`link_kind_at`] 识别。
#[cfg(windows)]
pub fn mount_id(path: &Path) -> Result<u64, PlatformError> {
    let file = windows_ffi::open_attributes(path, true)?;
    Ok(windows_ffi::identity_of_file(&file)?.dev)
}

// ---------------------------------------------------------------------------
// 跨平台：锁探测与元数据
// ---------------------------------------------------------------------------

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

#[cfg(test)]
mod tests {
    use super::reparse_is_unrecognized;

    #[test]
    fn only_reparse_points_not_reported_as_links_are_unrecognized() {
        // 目录 + reparse，被标准库报告为链接（符号链接、Junction、卷挂载点）：已识别，由链接类别细分。
        assert!(!reparse_is_unrecognized(0x410, true));
        // 目录 + reparse，未被报告为链接（云文件占位符、去重、AppExecLink 等）：无法识别，不得按普通目录放行。
        assert!(reparse_is_unrecognized(0x410, false));
        // 文件 + reparse 同理。
        assert!(reparse_is_unrecognized(0x420, false));
        // 没有 reparse 属性的普通目录与文件。
        assert!(!reparse_is_unrecognized(0x10, false));
        assert!(!reparse_is_unrecognized(0x20, false));
        // 其他属性位与 reparse 位组合。
        assert!(reparse_is_unrecognized(0x1 | 0x2 | 0x400, false));
    }
}
