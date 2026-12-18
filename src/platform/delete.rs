//! 受限删除的平台底层操作（Linux `openat2`/`unlinkat`；Windows 逐层句柄与重解析点/只读处置）。
//!
//! 本模块只负责按既定身份与约束执行单项删除与安全复核，不解释业务策略，
//! 也不得回退到拼接绝对路径递归删除。

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Component, Path};

use super::FileIdentity;

/// 拟删叶子项在执行前点必须满足的身份与链接预期。
#[derive(Debug, Clone, Copy)]
pub struct LeafExpectation {
    pub id: FileIdentity,
    pub nlink_now: u64,
    pub len: u64,
    pub is_symlink: bool,
}

/// 单次删除操作的结果：严格区分确认移除、确认未移除与结果未知。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeleteOutcome {
    Removed {
        reclaimed_bytes: u64,
        removed_last_link: Option<FileIdentity>,
    },
    NotRemoved {
        reason: String,
        /// Windows 只读重试失败时记录原只读位是否已安全恢复；其余情形为 `None`。
        read_only_restored: Option<bool>,
    },
    Unknown {
        reason: String,
        /// 若在清除只读位后发生结果未知，标记属性可能残留。
        attribute_residual: bool,
    },
}

fn single_normal_name(name: &OsStr) -> Result<&OsStr, String> {
    if name.is_empty() {
        return Err("目录项名称为空，拒绝操作".into());
    }
    let mut comps = Path::new(name).components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(seg)), None) if seg == name => Ok(name),
        _ => Err(format!(
            "目录项名称不是单个普通路径分量，拒绝操作: {}",
            crate::display::show_path(Path::new(name))
        )),
    }
}

// ---------------------------------------------------------------------------
// Linux：openat2 + unlinkat + statx
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
mod imp {
    use super::*;
    use rustix::fd::{AsFd, OwnedFd};
    use rustix::fs::{
        AtFlags, CWD, Mode, OFlags, RawDir, ResolveFlags, SeekFrom, StatxFlags, makedev, openat2,
        seek, statx, unlinkat,
    };
    use rustix::io::Errno;

    #[derive(Debug)]
    pub struct DirHandle {
        fd: OwnedFd,
    }

    #[derive(Debug)]
    pub struct PinnedAnchor {
        ancestors: Vec<DirHandle>,
        cand_name: OsString,
    }

    impl PinnedAnchor {
        pub fn parent(&self) -> Option<&DirHandle> {
            self.ancestors.last()
        }

        pub fn candidate_name(&self) -> &OsStr {
            &self.cand_name
        }
    }

    fn statx_fd(fd: &OwnedFd) -> Result<(FileIdentity, u64, u32), String> {
        let st = statx(
            fd,
            "",
            AtFlags::EMPTY_PATH,
            StatxFlags::TYPE | StatxFlags::INO | StatxFlags::MNT_ID,
        )
        .map_err(|e| format!("无法核验目录描述符状态: {}", io::Error::from(e)))?;
        if st.stx_mask & StatxFlags::MNT_ID.bits() == 0 {
            return Err("内核未返回目录描述符挂载 ID".into());
        }
        let id = FileIdentity {
            dev: makedev(st.stx_dev_major, st.stx_dev_minor),
            ino: st.stx_ino,
        };
        Ok((id, st.stx_mnt_id, u32::from(st.stx_mode)))
    }

    fn open_dir_segment(
        parent: impl AsFd,
        name: &OsStr,
        no_xdev: bool,
    ) -> Result<DirHandle, String> {
        let mut resolve = ResolveFlags::NO_SYMLINKS | ResolveFlags::BENEATH;
        if no_xdev {
            resolve |= ResolveFlags::NO_XDEV;
        }
        let oflags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let fd = openat2(parent, name, oflags, Mode::empty(), resolve).map_err(|errno| {
            format!(
                "无法按受控目录约束打开 {}: {}",
                crate::display::show_path(Path::new(name)),
                io::Error::from(errno)
            )
        })?;
        Ok(DirHandle { fd })
    }

    pub fn pin_candidate(
        candidate_path: &Path,
        expected_id: FileIdentity,
        expected_mount: u64,
    ) -> Result<(PinnedAnchor, DirHandle), String> {
        if !candidate_path.is_absolute() {
            return Err("候选路径必须为绝对路径".into());
        }
        let cand_name = candidate_path
            .file_name()
            .ok_or_else(|| "候选路径缺少末端目录名".to_owned())?
            .to_os_string();
        single_normal_name(&cand_name)?;
        let parent_path = candidate_path
            .parent()
            .ok_or_else(|| "候选路径缺少父目录".to_owned())?;

        let root_fd = openat2(
            CWD,
            "/",
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::empty(),
        )
        .map_err(|e| format!("无法打开根目录描述符: {}", io::Error::from(e)))?;

        let mut ancestors = vec![DirHandle { fd: root_fd }];
        for comp in parent_path.components() {
            match comp {
                Component::RootDir => {}
                Component::Normal(seg) => {
                    let parent = ancestors
                        .last()
                        .ok_or_else(|| "祖先描述符栈为空".to_owned())?;
                    let next = open_dir_segment(&parent.fd, seg, false)?;
                    ancestors.push(next);
                }
                _ => {
                    return Err(format!(
                        "候选父路径包含非法分量: {}",
                        crate::display::show_path(parent_path)
                    ));
                }
            }
        }

        let parent = ancestors
            .last()
            .ok_or_else(|| "缺少候选父目录描述符".to_owned())?;
        let cand_dir = open_dir_segment(&parent.fd, &cand_name, true)?;
        let (actual_id, actual_mount, mode) = statx_fd(&cand_dir.fd)?;
        if mode & libc_s_ifmt() != libc_s_ifdir() {
            return Err("候选打开后不再是普通目录".into());
        }
        if actual_id != expected_id || actual_mount != expected_mount {
            return Err("候选身份或挂载边界与预期不一致".into());
        }

        Ok((
            PinnedAnchor {
                ancestors,
                cand_name,
            },
            cand_dir,
        ))
    }

    pub fn open_child_dir(
        parent: &DirHandle,
        name: &OsStr,
        expected_id: FileIdentity,
        expected_mount: u64,
    ) -> Result<DirHandle, String> {
        let name = single_normal_name(name)?;
        let child = open_dir_segment(&parent.fd, name, true)?;
        let (actual_id, actual_mount, mode) = statx_fd(&child.fd)?;
        if mode & libc_s_ifmt() != libc_s_ifdir() {
            return Err(format!(
                "子目录 {} 类型变化",
                crate::display::show_path(Path::new(name))
            ));
        }
        if actual_id != expected_id || actual_mount != expected_mount {
            return Err(format!(
                "子目录 {} 身份或挂载边界发生变化",
                crate::display::show_path(Path::new(name))
            ));
        }
        Ok(child)
    }

    pub fn verify_dir(
        dir: &DirHandle,
        expected_id: FileIdentity,
        expected_mount: u64,
    ) -> Result<(), String> {
        let (actual_id, actual_mount, mode) = statx_fd(&dir.fd)?;
        if mode & libc_s_ifmt() != libc_s_ifdir() {
            return Err("目录描述符类型变化".into());
        }
        if actual_id != expected_id || actual_mount != expected_mount {
            return Err("目录身份或挂载边界发生变化".into());
        }
        Ok(())
    }

    pub fn list_names(dir: &DirHandle) -> io::Result<Vec<OsString>> {
        use std::os::unix::ffi::OsStrExt;
        seek(&dir.fd, SeekFrom::Start(0)).map_err(io::Error::from)?;
        let mut names = Vec::new();
        let mut buf = Vec::with_capacity(8192);
        'read: loop {
            'resize: {
                let mut iter = RawDir::new(&dir.fd, buf.spare_capacity_mut());
                while let Some(entry) = iter.next() {
                    let entry = match entry {
                        Err(Errno::INVAL) => break 'resize,
                        other => other.map_err(io::Error::from)?,
                    };
                    let bytes = entry.file_name().to_bytes();
                    if bytes == b"." || bytes == b".." {
                        continue;
                    }
                    names.push(OsStr::from_bytes(bytes).to_os_string());
                }
                break 'read;
            }
            let new_capacity = buf.capacity() * 2;
            buf.reserve(new_capacity);
        }
        Ok(names)
    }

    fn classify_unlink_error(
        errno: Errno,
        name: &OsStr,
        attribute_residual: bool,
    ) -> DeleteOutcome {
        let io_err = io::Error::from(errno);
        let label = crate::display::show_path(Path::new(name));
        match errno {
            Errno::ACCESS
            | Errno::PERM
            | Errno::ROFS
            | Errno::BUSY
            | Errno::ISDIR
            | Errno::NOTDIR
            | Errno::NOTEMPTY
            | Errno::EXIST
            | Errno::LOOP
            | Errno::XDEV
            | Errno::NAMETOOLONG
            | Errno::NOENT
            | Errno::FAULT
            | Errno::INVAL => DeleteOutcome::NotRemoved {
                reason: format!("删除 {label} 被拒绝或对象已不在预期状态: {io_err}"),
                read_only_restored: None,
            },
            _ => DeleteOutcome::Unknown {
                reason: format!("删除 {label} 后结果未决: {io_err}"),
                attribute_residual,
            },
        }
    }

    pub fn remove_leaf(
        parent: &DirHandle,
        name: &OsStr,
        expected: &LeafExpectation,
        expected_mount: u64,
        _on_readonly_retry: &mut dyn FnMut() -> Result<(), String>,
    ) -> DeleteOutcome {
        let name = match single_normal_name(name) {
            Ok(name) => name,
            Err(reason) => {
                return DeleteOutcome::NotRemoved {
                    reason,
                    read_only_restored: None,
                };
            }
        };
        let st = match statx(
            &parent.fd,
            name,
            AtFlags::SYMLINK_NOFOLLOW,
            StatxFlags::TYPE
                | StatxFlags::INO
                | StatxFlags::NLINK
                | StatxFlags::SIZE
                | StatxFlags::MNT_ID,
        ) {
            Ok(st) => st,
            Err(errno) => {
                return DeleteOutcome::NotRemoved {
                    reason: format!(
                        "临删核验 {} 失败: {}",
                        crate::display::show_path(Path::new(name)),
                        io::Error::from(errno)
                    ),
                    read_only_restored: None,
                };
            }
        };
        if st.stx_mask & StatxFlags::MNT_ID.bits() == 0 || st.stx_mnt_id != expected_mount {
            return DeleteOutcome::NotRemoved {
                reason: format!(
                    "临删核验 {} 挂载边界不一致，停止操作",
                    crate::display::show_path(Path::new(name))
                ),
                read_only_restored: None,
            };
        }
        let id = FileIdentity {
            dev: makedev(st.stx_dev_major, st.stx_dev_minor),
            ino: st.stx_ino,
        };
        if id != expected.id {
            return DeleteOutcome::NotRemoved {
                reason: format!(
                    "目标 {} 身份发生变化，拒绝删除替换对象",
                    crate::display::show_path(Path::new(name))
                ),
                read_only_restored: None,
            };
        }
        let fmt = u32::from(st.stx_mode) & libc_s_ifmt();
        if expected.is_symlink {
            if fmt != libc_s_iflnk() {
                return DeleteOutcome::NotRemoved {
                    reason: format!(
                        "目标 {} 不再是普通符号链接",
                        crate::display::show_path(Path::new(name))
                    ),
                    read_only_restored: None,
                };
            }
        } else {
            if fmt != libc_s_ifreg() {
                return DeleteOutcome::NotRemoved {
                    reason: format!(
                        "目标 {} 不再是普通文件",
                        crate::display::show_path(Path::new(name))
                    ),
                    read_only_restored: None,
                };
            }
            if u64::from(st.stx_nlink) != expected.nlink_now || st.stx_size != expected.len {
                return DeleteOutcome::NotRemoved {
                    reason: format!(
                        "目标 {} 链接数或长度发生外部变化，停止操作",
                        crate::display::show_path(Path::new(name))
                    ),
                    read_only_restored: None,
                };
            }
        }

        let was_last_link = !expected.is_symlink && st.stx_nlink == 1;
        match unlinkat(&parent.fd, name, AtFlags::empty()) {
            Ok(()) => {
                if expected.is_symlink {
                    DeleteOutcome::Removed {
                        reclaimed_bytes: 0,
                        removed_last_link: None,
                    }
                } else {
                    DeleteOutcome::Removed {
                        reclaimed_bytes: if was_last_link { expected.len } else { 0 },
                        removed_last_link: was_last_link.then_some(expected.id),
                    }
                }
            }
            Err(errno) => classify_unlink_error(errno, name, false),
        }
    }

    pub fn remove_empty_dir(
        parent: &DirHandle,
        name: &OsStr,
        expected_id: FileIdentity,
        expected_mount: u64,
    ) -> DeleteOutcome {
        let name = match single_normal_name(name) {
            Ok(name) => name,
            Err(reason) => {
                return DeleteOutcome::NotRemoved {
                    reason,
                    read_only_restored: None,
                };
            }
        };
        let st = match statx(
            &parent.fd,
            name,
            AtFlags::SYMLINK_NOFOLLOW,
            StatxFlags::TYPE | StatxFlags::INO | StatxFlags::MNT_ID,
        ) {
            Ok(st) => st,
            Err(errno) => {
                return DeleteOutcome::NotRemoved {
                    reason: format!(
                        "临删核验目录 {} 失败: {}",
                        crate::display::show_path(Path::new(name)),
                        io::Error::from(errno)
                    ),
                    read_only_restored: None,
                };
            }
        };
        let actual_id = FileIdentity {
            dev: makedev(st.stx_dev_major, st.stx_dev_minor),
            ino: st.stx_ino,
        };
        if st.stx_mask & StatxFlags::MNT_ID.bits() == 0
            || st.stx_mnt_id != expected_mount
            || u32::from(st.stx_mode) & libc_s_ifmt() != libc_s_ifdir()
            || actual_id != expected_id
        {
            return DeleteOutcome::NotRemoved {
                reason: format!(
                    "目录 {} 身份、类型或挂载边界发生变化，拒绝移除",
                    crate::display::show_path(Path::new(name))
                ),
                read_only_restored: None,
            };
        }
        match unlinkat(&parent.fd, name, AtFlags::REMOVEDIR) {
            Ok(()) => DeleteOutcome::Removed {
                reclaimed_bytes: 0,
                removed_last_link: None,
            },
            Err(errno) => classify_unlink_error(errno, name, false),
        }
    }

    const fn libc_s_ifmt() -> u32 {
        0o170000
    }
    const fn libc_s_ifdir() -> u32 {
        0o040000
    }
    const fn libc_s_ifreg() -> u32 {
        0o100000
    }
    const fn libc_s_iflnk() -> u32 {
        0o120000
    }
}

// ---------------------------------------------------------------------------
// Windows：逐层目录句柄（限制共享）+ SetFileInformationByHandle + 只读单次重试
// ---------------------------------------------------------------------------

#[cfg(windows)]
#[expect(
    unsafe_code,
    reason = "Windows 受限删除与单次只读位恢复使用 Win32 句柄接口，见各调用的 SAFETY 注释"
)]
mod imp {
    use super::*;
    use std::fs::{self, File, OpenOptions};
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::{AsRawHandle, IntoRawHandle};
    use std::path::PathBuf;
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, ERROR_DIR_NOT_EMPTY, ERROR_FILE_NOT_FOUND,
        ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_LOCK_VIOLATION, ERROR_NOT_SUPPORTED,
        ERROR_PATH_NOT_FOUND, ERROR_SHARING_VIOLATION, ERROR_WRITE_PROTECT, HANDLE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL,
        FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_TAG_INFO,
        FILE_BASIC_INFO, FILE_DISPOSITION_FLAG_DELETE, FILE_DISPOSITION_FLAG_POSIX_SEMANTICS,
        FILE_DISPOSITION_INFO, FILE_DISPOSITION_INFO_EX, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_READ,
        FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES, FileAttributeTagInfo, FileBasicInfo,
        FileDispositionInfo, FileDispositionInfoEx, GetFileInformationByHandle,
        GetFileInformationByHandleEx, SetFileInformationByHandle,
    };
    use windows_sys::Win32::System::SystemServices::IO_REPARSE_TAG_SYMLINK;

    #[derive(Debug)]
    pub struct DirHandle {
        file: File,
        path: PathBuf,
    }

    #[derive(Debug)]
    pub struct PinnedAnchor {
        ancestors: Vec<DirHandle>,
        cand_name: OsString,
    }

    impl PinnedAnchor {
        pub fn parent(&self) -> Option<&DirHandle> {
            self.ancestors.last()
        }

        pub fn candidate_name(&self) -> &OsStr {
            &self.cand_name
        }
    }

    fn zero_filetime() -> windows_sys::Win32::Foundation::FILETIME {
        windows_sys::Win32::Foundation::FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        }
    }

    fn handle_info(file: &File) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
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
        // SAFETY: `file` 为有效句柄，`info` 为本地可写结构，布局由 windows-sys 生成。
        if unsafe { GetFileInformationByHandle(file.as_raw_handle() as HANDLE, &mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(info)
    }

    fn info_identity(info: &BY_HANDLE_FILE_INFORMATION) -> FileIdentity {
        FileIdentity {
            dev: u64::from(info.dwVolumeSerialNumber),
            ino: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
        }
    }

    fn info_size(info: &BY_HANDLE_FILE_INFORMATION) -> u64 {
        (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow)
    }

    fn reparse_tag(file: &File) -> io::Result<u32> {
        let mut tag = FILE_ATTRIBUTE_TAG_INFO {
            FileAttributes: 0,
            ReparseTag: 0,
        };
        let size = u32::try_from(std::mem::size_of::<FILE_ATTRIBUTE_TAG_INFO>())
            .map_err(io::Error::other)?;
        // SAFETY: `file` 为有效句柄，`tag` 指向本地结构体，`size` 与其大小一致。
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
        Ok(tag.ReparseTag)
    }

    fn win_path(path: &Path) -> io::Result<PathBuf> {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        use std::path::Prefix;

        let abs = std::path::absolute(path)?;
        let mut units: Vec<u16> = abs.as_os_str().encode_wide().collect();
        if units.contains(&0) {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        if units.len() >= 240
            && let Some(Component::Prefix(prefix)) = abs.components().next()
        {
            match prefix.kind() {
                Prefix::Disk(_) => {
                    units.splice(..0, r"\\?\".encode_utf16());
                }
                Prefix::UNC(..) => {
                    units.splice(..2, r"\\?\UNC\".encode_utf16());
                }
                _ => {}
            }
        }
        Ok(PathBuf::from(OsString::from_wide(&units)))
    }

    fn open_pinned_dir(path: &Path) -> Result<DirHandle, String> {
        let open_path = win_path(path).map_err(|err| {
            format!(
                "无法构造安全目录路径 {}: {err}",
                crate::display::show_path(path)
            )
        })?;
        let file = OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES | FILE_LIST_DIRECTORY)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&open_path)
            .map_err(|err| {
                format!(
                    "无法固定目录句柄 {}: {err}",
                    crate::display::show_path(path)
                )
            })?;
        let info = handle_info(&file).map_err(|err| {
            format!(
                "无法查询目录句柄信息 {}: {err}",
                crate::display::show_path(path)
            )
        })?;
        if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(format!(
                "目录 {} 为重解析点，拒绝进入",
                crate::display::show_path(path)
            ));
        }
        if info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY == 0 {
            return Err(format!(
                "路径 {} 不是普通目录",
                crate::display::show_path(path)
            ));
        }
        Ok(DirHandle {
            file,
            path: path.to_path_buf(),
        })
    }

    pub fn pin_candidate(
        candidate_path: &Path,
        expected_id: FileIdentity,
        expected_mount: u64,
    ) -> Result<(PinnedAnchor, DirHandle), String> {
        let abs = std::path::absolute(candidate_path)
            .map_err(|err| format!("无法规范化候选路径: {err}"))?;
        let cand_name = abs
            .file_name()
            .ok_or_else(|| "候选路径缺少末端目录名".to_owned())?
            .to_os_string();
        single_normal_name(&cand_name)?;
        let parent_path = abs
            .parent()
            .ok_or_else(|| "候选路径缺少父目录".to_owned())?;

        let mut ancestors = Vec::new();
        let mut current = PathBuf::new();
        for comp in parent_path.components() {
            match comp {
                Component::Prefix(prefix) => {
                    current.push(prefix.as_os_str());
                }
                Component::RootDir => {
                    current.push(comp.as_os_str());
                    ancestors.push(open_pinned_dir(&current)?);
                }
                Component::Normal(seg) => {
                    current.push(seg);
                    ancestors.push(open_pinned_dir(&current)?);
                }
                _ => {
                    return Err(format!(
                        "候选父路径包含非法分量: {}",
                        crate::display::show_path(parent_path)
                    ));
                }
            }
        }
        if ancestors.is_empty() {
            return Err("无法建立 Windows 祖先目录句柄链".into());
        }

        let cand_path = parent_path.join(&cand_name);
        let cand_dir = open_pinned_dir(&cand_path)?;
        verify_dir(&cand_dir, expected_id, expected_mount)?;
        Ok((
            PinnedAnchor {
                ancestors,
                cand_name,
            },
            cand_dir,
        ))
    }

    pub fn open_child_dir(
        parent: &DirHandle,
        name: &OsStr,
        expected_id: FileIdentity,
        expected_mount: u64,
    ) -> Result<DirHandle, String> {
        let name = single_normal_name(name)?;
        let path = parent.path.join(name);
        let dir = open_pinned_dir(&path)?;
        verify_dir(&dir, expected_id, expected_mount)?;
        Ok(dir)
    }

    pub fn verify_dir(
        dir: &DirHandle,
        expected_id: FileIdentity,
        expected_mount: u64,
    ) -> Result<(), String> {
        let info = handle_info(&dir.file).map_err(|err| format!("无法核验目录句柄: {err}"))?;
        if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
            || info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY == 0
        {
            return Err("目录句柄类型变更为非普通目录或重解析点".into());
        }
        let id = info_identity(&info);
        if id != expected_id || id.dev != expected_mount {
            return Err("目录句柄身份或卷序列号发生变化".into());
        }
        Ok(())
    }

    pub fn list_names(dir: &DirHandle) -> io::Result<Vec<OsString>> {
        let read_path = win_path(&dir.path)?;
        let mut names = Vec::new();
        for entry in fs::read_dir(&read_path)? {
            names.push(entry?.file_name());
        }
        Ok(names)
    }

    fn open_for_delete(path: &Path, write_attrs: bool) -> io::Result<File> {
        let open_path = win_path(path)?;
        let mut access = DELETE | FILE_READ_ATTRIBUTES;
        if write_attrs {
            access |= FILE_WRITE_ATTRIBUTES;
        }
        OpenOptions::new()
            .access_mode(access)
            .share_mode(0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&open_path)
    }

    fn mark_delete(file: &File) -> io::Result<()> {
        let info_ex = FILE_DISPOSITION_INFO_EX {
            Flags: FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS,
        };
        let size_ex = u32::try_from(std::mem::size_of::<FILE_DISPOSITION_INFO_EX>())
            .map_err(io::Error::other)?;
        // SAFETY: `file` 为有效句柄，`info_ex` 指向本地结构体，`size_ex` 与其大小一致。
        let ok = unsafe {
            SetFileInformationByHandle(
                file.as_raw_handle() as HANDLE,
                FileDispositionInfoEx,
                (&info_ex as *const FILE_DISPOSITION_INFO_EX).cast(),
                size_ex,
            )
        };
        if ok != 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        if !matches!(
            err.raw_os_error().map(|c| c as u32),
            Some(ERROR_INVALID_FUNCTION | ERROR_NOT_SUPPORTED | ERROR_INVALID_PARAMETER)
        ) {
            return Err(err);
        }

        let info = FILE_DISPOSITION_INFO { DeleteFile: 1 };
        let size = u32::try_from(std::mem::size_of::<FILE_DISPOSITION_INFO>())
            .map_err(io::Error::other)?;
        // SAFETY: `file` 为有效句柄，`info` 指向本地结构体，`size` 与其大小一致。
        let ok = unsafe {
            SetFileInformationByHandle(
                file.as_raw_handle() as HANDLE,
                FileDispositionInfo,
                (&info as *const FILE_DISPOSITION_INFO).cast(),
                size,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn set_basic_attributes(file: &File, attributes: u32) -> io::Result<()> {
        let info = FILE_BASIC_INFO {
            CreationTime: 0,
            LastAccessTime: 0,
            LastWriteTime: 0,
            ChangeTime: 0,
            FileAttributes: attributes,
        };
        let size =
            u32::try_from(std::mem::size_of::<FILE_BASIC_INFO>()).map_err(io::Error::other)?;
        // SAFETY: `file` 为有效可写属性句柄，`info` 指向本地结构体，`size` 与其大小一致。
        let ok = unsafe {
            SetFileInformationByHandle(
                file.as_raw_handle() as HANDLE,
                FileBasicInfo,
                (&info as *const FILE_BASIC_INFO).cast(),
                size,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn close_checked(file: File) -> io::Result<()> {
        let raw = file.into_raw_handle() as HANDLE;
        // SAFETY: `raw` 刚通过 `into_raw_handle` 从唯一 `File` 取得所有权，仅在此关闭一次。
        if unsafe { CloseHandle(raw) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn is_deterministic_non_removal(err: &io::Error) -> bool {
        matches!(
            err.raw_os_error().map(|c| c as u32),
            Some(
                ERROR_ACCESS_DENIED
                    | ERROR_SHARING_VIOLATION
                    | ERROR_LOCK_VIOLATION
                    | ERROR_DIR_NOT_EMPTY
                    | ERROR_FILE_NOT_FOUND
                    | ERROR_PATH_NOT_FOUND
                    | ERROR_WRITE_PROTECT
                    | ERROR_INVALID_PARAMETER
                    | ERROR_NOT_SUPPORTED
            )
        )
    }

    fn verify_leaf_handle(
        file: &File,
        expected: &LeafExpectation,
        expected_mount: u64,
        name: &OsStr,
    ) -> Result<BY_HANDLE_FILE_INFORMATION, String> {
        let label = crate::display::show_path(Path::new(name));
        let info = handle_info(file).map_err(|err| format!("无法核验 {label} 句柄信息: {err}"))?;
        let id = info_identity(&info);
        if id != expected.id || id.dev != expected_mount {
            return Err(format!("目标 {label} 身份或卷发生外部变化，拒绝删除"));
        }
        if expected.is_symlink {
            if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
                return Err(format!("目标 {label} 不再是符号链接"));
            }
            let tag =
                reparse_tag(file).map_err(|err| format!("无法识别 {label} 重解析标签: {err}"))?;
            if tag != IO_REPARSE_TAG_SYMLINK {
                return Err(format!("目标 {label} 重解析标签变为 {tag:#x}，禁止解除"));
            }
        } else {
            if info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
                return Err(format!("目标 {label} 变为目录，拒绝操作"));
            }
            if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return Err(format!("目标 {label} 变为重解析点，拒绝操作"));
            }
            if u64::from(info.nNumberOfLinks) != expected.nlink_now
                || info_size(&info) != expected.len
            {
                return Err(format!("目标 {label} 链接数或长度发生变化，停止操作"));
            }
        }
        Ok(info)
    }

    pub fn remove_leaf(
        parent: &DirHandle,
        name: &OsStr,
        expected: &LeafExpectation,
        expected_mount: u64,
        on_readonly_retry: &mut dyn FnMut() -> Result<(), String>,
    ) -> DeleteOutcome {
        let name = match single_normal_name(name) {
            Ok(name) => name,
            Err(reason) => {
                return DeleteOutcome::NotRemoved {
                    reason,
                    read_only_restored: None,
                };
            }
        };
        let path = parent.path.join(name);
        let label = crate::display::show_path(Path::new(name));
        let file = match open_for_delete(&path, false) {
            Ok(file) => file,
            Err(err) => {
                return DeleteOutcome::NotRemoved {
                    reason: format!("无法打开待删项 {label}: {err}"),
                    read_only_restored: None,
                };
            }
        };
        let info = match verify_leaf_handle(&file, expected, expected_mount, name) {
            Ok(info) => info,
            Err(reason) => {
                return DeleteOutcome::NotRemoved {
                    reason,
                    read_only_restored: None,
                };
            }
        };
        let was_last_link = !expected.is_symlink && info.nNumberOfLinks == 1;

        match mark_delete(&file) {
            Ok(()) => match close_checked(file) {
                Ok(()) => DeleteOutcome::Removed {
                    reclaimed_bytes: if was_last_link { expected.len } else { 0 },
                    removed_last_link: was_last_link.then_some(expected.id),
                },
                Err(err) => DeleteOutcome::Unknown {
                    reason: format!("关闭已标记删除句柄 {label} 失败: {err}"),
                    attribute_residual: false,
                },
            },
            Err(err)
                if err.raw_os_error().map(|c| c as u32) == Some(ERROR_ACCESS_DENIED)
                    && !expected.is_symlink
                    && (info.dwFileAttributes & FILE_ATTRIBUTE_READONLY != 0)
                    && info.nNumberOfLinks == 1 =>
            {
                let old_attrs = info.dwFileAttributes;
                drop(file);
                if let Err(reason) = on_readonly_retry() {
                    return DeleteOutcome::NotRemoved {
                        reason: format!("只读重试前复核未通过（未修改属性）: {reason}"),
                        read_only_restored: None,
                    };
                }
                let retry_file = match open_for_delete(&path, true) {
                    Ok(file) => file,
                    Err(open_err) => {
                        return DeleteOutcome::NotRemoved {
                            reason: format!("只读重试无法打开 {label}（未修改属性）: {open_err}"),
                            read_only_restored: None,
                        };
                    }
                };
                let retry_info =
                    match verify_leaf_handle(&retry_file, expected, expected_mount, name) {
                        Ok(info)
                            if (info.dwFileAttributes & FILE_ATTRIBUTE_READONLY != 0)
                                && info.nNumberOfLinks == 1 =>
                        {
                            info
                        }
                        Ok(_) => {
                            return DeleteOutcome::NotRemoved {
                                reason: format!(
                                    "{label} 在重试前只读状态或链接数变化（未修改属性）"
                                ),
                                read_only_restored: None,
                            };
                        }
                        Err(reason) => {
                            return DeleteOutcome::NotRemoved {
                                reason,
                                read_only_restored: None,
                            };
                        }
                    };
                let _ = retry_info;
                let mut cleared = old_attrs & !FILE_ATTRIBUTE_READONLY;
                if cleared == 0 {
                    cleared = FILE_ATTRIBUTE_NORMAL;
                }
                if let Err(attr_err) = set_basic_attributes(&retry_file, cleared) {
                    return DeleteOutcome::NotRemoved {
                        reason: format!("清除只读位失败 {label}: {attr_err}"),
                        read_only_restored: None,
                    };
                }
                // 清除只读位后、重试删除前再次核验边界、身份与单链接。
                let post_clear_ok = on_readonly_retry().and_then(|()| {
                    let after = verify_leaf_handle(&retry_file, expected, expected_mount, name)?;
                    if after.nNumberOfLinks != 1 {
                        return Err(format!("{label} 清除属性后变为多硬链接"));
                    }
                    Ok(())
                });
                if let Err(reason) = post_clear_ok {
                    let restored = safe_restore_readonly(
                        &retry_file,
                        expected,
                        expected_mount,
                        old_attrs,
                        on_readonly_retry,
                    );
                    return DeleteOutcome::NotRemoved {
                        reason: format!("清除只读位后重试前复核未通过: {reason}"),
                        read_only_restored: Some(restored),
                    };
                }
                match mark_delete(&retry_file) {
                    Ok(()) => match close_checked(retry_file) {
                        Ok(()) => DeleteOutcome::Removed {
                            reclaimed_bytes: expected.len,
                            removed_last_link: Some(expected.id),
                        },
                        Err(close_err) => DeleteOutcome::Unknown {
                            reason: format!("只读重试后关闭句柄 {label} 失败: {close_err}"),
                            attribute_residual: true,
                        },
                    },
                    Err(retry_err) if is_deterministic_non_removal(&retry_err) => {
                        let restored = safe_restore_readonly(
                            &retry_file,
                            expected,
                            expected_mount,
                            old_attrs,
                            on_readonly_retry,
                        );
                        DeleteOutcome::NotRemoved {
                            reason: format!("只读重试删除 {label} 失败: {retry_err}"),
                            read_only_restored: Some(restored),
                        }
                    }
                    Err(retry_err) => DeleteOutcome::Unknown {
                        reason: format!("只读重试删除 {label} 后结果未决: {retry_err}"),
                        attribute_residual: true,
                    },
                }
            }
            Err(err) if is_deterministic_non_removal(&err) => DeleteOutcome::NotRemoved {
                reason: format!("删除 {label} 失败: {err}"),
                read_only_restored: None,
            },
            Err(err) => DeleteOutcome::Unknown {
                reason: format!("删除 {label} 后结果未决: {err}"),
                attribute_residual: false,
            },
        }
    }

    fn safe_restore_readonly(
        file: &File,
        expected: &LeafExpectation,
        expected_mount: u64,
        old_attrs: u32,
        on_readonly_retry: &mut dyn FnMut() -> Result<(), String>,
    ) -> bool {
        if on_readonly_retry().is_err() {
            return false;
        }
        let Ok(info) = handle_info(file) else {
            return false;
        };
        let id = info_identity(&info);
        if id != expected.id
            || id.dev != expected_mount
            || info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT)
                != 0
            || info.nNumberOfLinks != 1
        {
            return false;
        }
        set_basic_attributes(file, old_attrs).is_ok()
    }

    pub fn remove_empty_dir(
        parent: &DirHandle,
        name: &OsStr,
        expected_id: FileIdentity,
        expected_mount: u64,
    ) -> DeleteOutcome {
        let name = match single_normal_name(name) {
            Ok(name) => name,
            Err(reason) => {
                return DeleteOutcome::NotRemoved {
                    reason,
                    read_only_restored: None,
                };
            }
        };
        let path = parent.path.join(name);
        let label = crate::display::show_path(Path::new(name));
        let file = match open_for_delete(&path, false) {
            Ok(file) => file,
            Err(err) => {
                return DeleteOutcome::NotRemoved {
                    reason: format!("无法打开待删空目录 {label}: {err}"),
                    read_only_restored: None,
                };
            }
        };
        let info = match handle_info(&file) {
            Ok(info) => info,
            Err(err) => {
                return DeleteOutcome::NotRemoved {
                    reason: format!("无法核验目录 {label} 句柄信息: {err}"),
                    read_only_restored: None,
                };
            }
        };
        let id = info_identity(&info);
        if id != expected_id
            || id.dev != expected_mount
            || info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
            || info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY == 0
        {
            return DeleteOutcome::NotRemoved {
                reason: format!("目录 {label} 身份、类型或卷发生变化，拒绝移除"),
                read_only_restored: None,
            };
        }
        match mark_delete(&file) {
            Ok(()) => match close_checked(file) {
                Ok(()) => DeleteOutcome::Removed {
                    reclaimed_bytes: 0,
                    removed_last_link: None,
                },
                Err(err) => DeleteOutcome::Unknown {
                    reason: format!("关闭已标记删除目录句柄 {label} 失败: {err}"),
                    attribute_residual: false,
                },
            },
            Err(err) if is_deterministic_non_removal(&err) => DeleteOutcome::NotRemoved {
                reason: format!("移除目录 {label} 失败: {err}"),
                read_only_restored: None,
            },
            Err(err) => DeleteOutcome::Unknown {
                reason: format!("移除目录 {label} 后结果未决: {err}"),
                attribute_residual: false,
            },
        }
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
mod imp {
    use super::*;

    #[derive(Debug)]
    pub struct DirHandle;

    #[derive(Debug)]
    pub struct PinnedAnchor {
        cand_name: OsString,
    }

    impl PinnedAnchor {
        pub fn parent(&self) -> Option<&DirHandle> {
            None
        }

        pub fn candidate_name(&self) -> &OsStr {
            &self.cand_name
        }
    }

    pub fn pin_candidate(
        _candidate_path: &Path,
        _expected_id: FileIdentity,
        _expected_mount: u64,
    ) -> Result<(PinnedAnchor, DirHandle), String> {
        Err("当前平台尚未核验受限路径删除约束，拒绝执行真实清理".into())
    }

    pub fn open_child_dir(
        _parent: &DirHandle,
        _name: &OsStr,
        _expected_id: FileIdentity,
        _expected_mount: u64,
    ) -> Result<DirHandle, String> {
        Err("当前平台尚未核验受限路径删除约束".into())
    }

    pub fn verify_dir(
        _dir: &DirHandle,
        _expected_id: FileIdentity,
        _expected_mount: u64,
    ) -> Result<(), String> {
        Err("当前平台尚未核验受限路径删除约束".into())
    }

    pub fn list_names(_dir: &DirHandle) -> io::Result<Vec<OsString>> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "当前平台尚未核验受限路径删除约束",
        ))
    }

    pub fn remove_leaf(
        _parent: &DirHandle,
        _name: &OsStr,
        _expected: &LeafExpectation,
        _expected_mount: u64,
        _on_readonly_retry: &mut dyn FnMut() -> Result<(), String>,
    ) -> DeleteOutcome {
        DeleteOutcome::NotRemoved {
            reason: "当前平台尚未核验受限路径删除约束".into(),
            read_only_restored: None,
        }
    }

    pub fn remove_empty_dir(
        _parent: &DirHandle,
        _name: &OsStr,
        _expected_id: FileIdentity,
        _expected_mount: u64,
    ) -> DeleteOutcome {
        DeleteOutcome::NotRemoved {
            reason: "当前平台尚未核验受限路径删除约束".into(),
            read_only_restored: None,
        }
    }
}

pub use imp::{
    DirHandle, list_names, open_child_dir, pin_candidate, remove_empty_dir, remove_leaf, verify_dir,
};

#[cfg(test)]
mod tests {
    use super::imp::PinnedAnchor;
    use super::*;
    use crate::platform;
    use std::fs;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn single_normal_name_rejects_traversal_and_separators() {
        assert!(single_normal_name(OsStr::new("file.txt")).is_ok());
        for bad in ["", ".", "..", "a/b", "/abs"] {
            assert!(single_normal_name(OsStr::new(bad)).is_err(), "{bad:?}");
        }
        #[cfg(windows)]
        assert!(single_normal_name(OsStr::new(r"a\b")).is_err());
    }

    #[test]
    fn pinned_candidate_deletes_leaves_and_empty_dir_and_rejects_symlinks() -> TestResult {
        let tmp = tempfile::tempdir()?;
        let sentinel = tmp.path().join("sentinel");
        fs::create_dir(&sentinel)?;
        fs::write(sentinel.join("keep.txt"), b"keep")?;

        let target = tmp.path().join("target");
        let sub = target.join("sub");
        fs::create_dir_all(&sub)?;
        let file = sub.join("a.bin");
        fs::write(&file, b"hello")?;
        let link = target.join("escape");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&sentinel, &link)?;
        #[cfg(windows)]
        let link_created = std::os::windows::fs::symlink_dir(&sentinel, &link).is_ok();

        let target_id = platform::identity_at(&target)?;
        let target_mount = platform::mount_id(&target)?;
        let sub_id = platform::identity_at(&sub)?;
        let file_id = platform::identity_at(&file)?;

        let (anchor, cand_dir) = pin_candidate(&target, target_id, target_mount)?;
        assert!(list_names(&cand_dir)?.contains(&OsString::from("sub")));

        let sub_dir = open_child_dir(&cand_dir, OsStr::new("sub"), sub_id, target_mount)?;
        let mut noop = || Ok(());
        let outcome = remove_leaf(
            &sub_dir,
            OsStr::new("a.bin"),
            &LeafExpectation {
                id: file_id,
                nlink_now: 1,
                len: 5,
                is_symlink: false,
            },
            target_mount,
            &mut noop,
        );
        assert_eq!(
            outcome,
            DeleteOutcome::Removed {
                reclaimed_bytes: 5,
                removed_last_link: Some(file_id),
            }
        );

        #[cfg(unix)]
        {
            let link_id = platform::identity_at(&link)?;
            assert_eq!(
                remove_leaf(
                    &cand_dir,
                    OsStr::new("escape"),
                    &LeafExpectation {
                        id: link_id,
                        nlink_now: 1,
                        len: 0,
                        is_symlink: true,
                    },
                    target_mount,
                    &mut noop,
                ),
                DeleteOutcome::Removed {
                    reclaimed_bytes: 0,
                    removed_last_link: None,
                }
            );
        }
        #[cfg(windows)]
        if link_created {
            let link_id = platform::identity_at(&link)?;
            assert_eq!(
                remove_leaf(
                    &cand_dir,
                    OsStr::new("escape"),
                    &LeafExpectation {
                        id: link_id,
                        nlink_now: 1,
                        len: 0,
                        is_symlink: true,
                    },
                    target_mount,
                    &mut noop,
                ),
                DeleteOutcome::Removed {
                    reclaimed_bytes: 0,
                    removed_last_link: None,
                }
            );
        } else {
            fs::remove_dir_all(&link).ok();
        }

        drop(sub_dir);
        assert_eq!(
            remove_empty_dir(&cand_dir, OsStr::new("sub"), sub_id, target_mount),
            DeleteOutcome::Removed {
                reclaimed_bytes: 0,
                removed_last_link: None,
            }
        );

        drop(cand_dir);
        let parent = anchor.parent().ok_or("missing parent")?;
        // 只在无未删分支时移除空候选根。
        if fs::read_dir(&target)?.next().is_none() {
            assert_eq!(
                remove_empty_dir(parent, anchor.candidate_name(), target_id, target_mount),
                DeleteOutcome::Removed {
                    reclaimed_bytes: 0,
                    removed_last_link: None,
                }
            );
            assert!(!target.exists());
        }
        assert_eq!(fs::read(sentinel.join("keep.txt"))?, b"keep");
        Ok(())
    }

    #[test]
    fn identity_mismatch_before_delete_refuses_replacement() -> TestResult {
        let tmp = tempfile::tempdir()?;
        let target = tmp.path().join("target");
        fs::create_dir(&target)?;
        let f = target.join("a.bin");
        fs::write(&f, b"old")?;
        let old_id = platform::identity_at(&f)?;
        let target_id = platform::identity_at(&target)?;
        let target_mount = platform::mount_id(&target)?;

        let (_anchor, cand_dir) = pin_candidate(&target, target_id, target_mount)?;
        fs::rename(&f, tmp.path().join("old"))?;
        fs::write(&f, b"new")?;
        let mut noop = || Ok(());
        let outcome = remove_leaf(
            &cand_dir,
            OsStr::new("a.bin"),
            &LeafExpectation {
                id: old_id,
                nlink_now: 1,
                len: 3,
                is_symlink: false,
            },
            target_mount,
            &mut noop,
        );
        assert!(matches!(outcome, DeleteOutcome::NotRemoved { .. }));
        assert_eq!(fs::read(&f)?, b"new");
        Ok(())
    }

    #[test]
    fn verify_dir_and_hardlink_nlink_checks_work() -> TestResult {
        let tmp = tempfile::tempdir()?;
        let target = tmp.path().join("target");
        fs::create_dir(&target)?;
        let a = target.join("a.bin");
        let b = tmp.path().join("outside.bin");
        fs::write(&a, b"data")?;
        fs::hard_link(&a, &b)?;

        let id = platform::identity_at(&a)?;
        let target_id = platform::identity_at(&target)?;
        let target_mount = platform::mount_id(&target)?;

        let (anchor, cand_dir): (PinnedAnchor, DirHandle) =
            pin_candidate(&target, target_id, target_mount)?;
        verify_dir(&cand_dir, target_id, target_mount)?;
        assert!(anchor.parent().is_some());

        // nlink == 2 时移除一个链接，不计入释放字节，外部链接仍保留。
        let mut noop = || Ok(());
        assert_eq!(
            remove_leaf(
                &cand_dir,
                OsStr::new("a.bin"),
                &LeafExpectation {
                    id,
                    nlink_now: 2,
                    len: 4,
                    is_symlink: false,
                },
                target_mount,
                &mut noop,
            ),
            DeleteOutcome::Removed {
                reclaimed_bytes: 0,
                removed_last_link: None,
            }
        );
        assert!(!a.exists());
        assert_eq!(fs::read(&b)?, b"data");
        assert_eq!(platform::link_count_at(&b)?, 1);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn linux_pin_candidate_refuses_symlink_ancestor() -> TestResult {
        let tmp = tempfile::tempdir()?;
        let real = tmp.path().join("real");
        let sub = real.join("target");
        fs::create_dir_all(&sub)?;
        let link = tmp.path().join("alias");
        std::os::unix::fs::symlink(&real, &link)?;
        let target_id = platform::identity_at(&sub)?;
        let target_mount = platform::mount_id(&sub)?;
        assert!(pin_candidate(&link.join("target"), target_id, target_mount).is_err());
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn windows_readonly_retry_and_restore_and_junction_safety() -> TestResult {
        let tmp = tempfile::tempdir()?;
        let target = tmp.path().join("target");
        let sentinel = tmp.path().join("sentinel");
        fs::create_dir_all(&target)?;
        fs::create_dir_all(&sentinel)?;
        fs::write(sentinel.join("keep.txt"), b"keep")?;

        // 1) 单链接只读文件：首删失败后经复核清除只读位并一次重试成功。
        let ro = target.join("ro.bin");
        fs::write(&ro, b"123456")?;
        let mut perms = fs::metadata(&ro)?.permissions();
        perms.set_readonly(true);
        fs::set_permissions(&ro, perms)?;

        let ro_id = platform::identity_at(&ro)?;
        let target_id = platform::identity_at(&target)?;
        let target_mount = platform::mount_id(&target)?;
        let (_anchor, cand_dir) = pin_candidate(&target, target_id, target_mount)?;

        // 重试前复核拒绝时，不得修改只读位。
        let mut deny_retry = || Err("marker appeared".to_owned());
        let refused = remove_leaf(
            &cand_dir,
            OsStr::new("ro.bin"),
            &LeafExpectation {
                id: ro_id,
                nlink_now: 1,
                len: 6,
                is_symlink: false,
            },
            target_mount,
            &mut deny_retry,
        );
        assert!(matches!(
            refused,
            DeleteOutcome::NotRemoved {
                read_only_restored: None,
                ..
            }
        ));
        assert!(fs::metadata(&ro)?.permissions().readonly());

        // 复核通过时清除只读位并成功删除。
        let mut allow_retry = || Ok(());
        let removed = remove_leaf(
            &cand_dir,
            OsStr::new("ro.bin"),
            &LeafExpectation {
                id: ro_id,
                nlink_now: 1,
                len: 6,
                is_symlink: false,
            },
            target_mount,
            &mut allow_retry,
        );
        assert_eq!(
            removed,
            DeleteOutcome::Removed {
                reclaimed_bytes: 6,
                removed_last_link: Some(ro_id),
            }
        );
        assert!(!ro.exists());

        // 2) Junction 禁止被 open_child_dir、remove_leaf 或 remove_empty_dir 处理。
        let junc = target.join("junc");
        let status = std::process::Command::new("cmd")
            .args(["/D", "/C", "mklink", "/J"])
            .arg(&junc)
            .arg(&sentinel)
            .output()?;
        assert!(status.status.success(), "{status:?}");
        let junc_id = platform::identity_at(&junc)?;
        assert!(open_child_dir(&cand_dir, OsStr::new("junc"), junc_id, target_mount).is_err());
        assert!(matches!(
            remove_leaf(
                &cand_dir,
                OsStr::new("junc"),
                &LeafExpectation {
                    id: junc_id,
                    nlink_now: 1,
                    len: 0,
                    is_symlink: true,
                },
                target_mount,
                &mut allow_retry,
            ),
            DeleteOutcome::NotRemoved { .. }
        ));
        assert!(matches!(
            remove_empty_dir(&cand_dir, OsStr::new("junc"), junc_id, target_mount),
            DeleteOutcome::NotRemoved { .. }
        ));
        assert_eq!(fs::read(sentinel.join("keep.txt"))?, b"keep");

        // 3) 固定祖先句柄期间，外部重命名候选或祖先被拒绝。
        assert!(fs::rename(&target, tmp.path().join("renamed")).is_err());
        Ok(())
    }
}
