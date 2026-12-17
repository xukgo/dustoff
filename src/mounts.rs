//! 绑定挂载别名发现（仅 Linux，读取 `/proc/self/mountinfo`）。
//!
//! 同一个目录对象可以经绑定挂载出现在多个路径下。排除路径与豁免标记按词法路径与祖先目录判定，
//! 因此仅扫描别名入口时，保护范围（排除路径、最外层配置根内的标记）可能被绕过。本模块只做一件事：
//! 由 mountinfo 推出“某个扫描入口在同一文件系统内部路径上的其他可见入口”，交给发现阶段按既有的
//! 由外向内核验（[`crate::discovery`] 的入口核验）判定保护关系。
//!
//! 边界（详见 docs/design/discovery.md#绑定挂载别名保护）：
//! - mountinfo 只用于**推导候选**，推导出的路径不是已证明的对象身份；调用方必须再用目录对象身份、
//!   挂载 ID 核验，核验不一致一律按“无法确定”处理，不得当作“无冲突”。
//! - 只覆盖当前进程挂载命名空间与根目录下可见的挂载；其他命名空间或根目录之外的入口不可见，
//!   “没有找到别名”不等于“不存在别名”。
//! - 每次运行只读取一次，不缓存结论，不遍历文件系统，不进入任何受保护目录。

use std::path::PathBuf;

/// 与某个被扫描路径存在目录包含关系的另一个可见挂载（同一文件系统内，挂载根与该路径的内部路径互为前缀）。
///
/// 该挂载的入口位于 `point`。若 `point` 处于受保护范围，则 `covers` 子树内的内容经另一入口受保护：
/// 挂载根位于被扫描路径之内时，`covers` 是该挂载根在被扫描路径下对应的词法路径；
/// 被扫描路径位于挂载根之内（含相同）时，`covers` 就是被扫描路径本身。词法路径由快照推导，不是已证明的对象身份。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Related {
    pub mount: u64,
    pub point: PathBuf,
    pub covers: PathBuf,
    /// 被扫描路径位于该挂载的挂载根之内（含相同）时，被扫描路径经该挂载可达的另一个入口。
    /// 入口被后挂载者遮盖或位于其内部另一挂载之下时没有这个入口（`None`），但 `covers` 的保护范围仍然保留。
    pub alias: Option<PathBuf>,
}

/// 一个被扫描路径在挂载快照中的全部关系：它所在挂载的 ID（mountinfo 第 1 字段，与 `statx` 的 `stx_mnt_id` 一致）
/// 与相关挂载。同一次推导同时服务保护范围的传递与别名入口的核验，不重复计算。
///
/// 挂载 ID 只有 Linux 的挂载快照才有：`mount` 为 `None` 表示本平台没有挂载快照（核验不适用），
/// 不是“ID 为 0”，也不是读取失败（失败由 [`MountView::related`] 返回 `Err`）。字段私有，调用方只能经
/// [`Relations::confirm_mount`] 核对实际观察，不得自行比较数值。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Relations {
    mount: Option<u64>,
    pub entries: Vec<Related>,
}

impl Relations {
    /// 核对实际观察到的挂载 ID 与快照一致。有快照而不一致是错误（mountinfo 与内核观察不符，
    /// 无法可靠判断别名，即使没有任何别名也不例外）；没有快照的平台不适用，不做比较。
    pub fn confirm_mount(&self, actual: u64) -> Result<(), String> {
        match self.mount {
            Some(snapshot) if snapshot != actual => Err(format!(
                "挂载信息与实际观察不一致: 路径所在挂载 ID 在 mountinfo 中为 {snapshot}，实际为 {actual}"
            )),
            _ => Ok(()),
        }
    }

    /// 没有挂载快照的平台（非 Linux）：无任何关系，挂载 ID 核验不适用。
    #[cfg(any(test, not(target_os = "linux")))]
    pub fn without_snapshot() -> Self {
        Self {
            mount: None,
            entries: Vec::new(),
        }
    }

    /// 测试专用：改写快照中的挂载 ID。
    #[cfg(all(test, target_os = "linux"))]
    pub fn with_mount(mut self, id: u64) -> Self {
        self.mount = Some(id);
        self
    }
}

#[cfg(target_os = "linux")]
pub use linux::MountView;

#[cfg(not(target_os = "linux"))]
pub use other::MountView;

/// 读取本次运行的挂载快照。读取或解析失败返回原因，调用方须据此停止全部候选。
pub fn load() -> Result<MountView, String> {
    MountView::load()
}

/// 非 Linux 平台：没有挂载快照，挂载 ID 核验与别名推导不适用（Windows 的卷、挂载点与 Junction 由
/// `platform` 的身份与 reparse 标签检查处理），不产生任何虚假的快照观察值。
#[cfg(not(target_os = "linux"))]
mod other {
    use super::Relations;
    use std::path::Path;

    #[derive(Debug, Default)]
    pub struct MountView;

    impl MountView {
        pub fn load() -> Result<Self, String> {
            Ok(Self)
        }

        pub fn related(&self, _path: &Path) -> Result<Relations, String> {
            Ok(Relations::without_snapshot())
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::{Related, Relations};
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    use std::path::{Path, PathBuf};

    /// mountinfo 的读取来源，用于错误信息。
    const SOURCE: &str = "/proc/self/mountinfo";

    #[derive(Debug, Clone)]
    struct Mount {
        id: u64,
        parent: u64,
        /// `major:minor`，按文本比较：仅用于判断是否同一文件系统，不与 `st_dev` 比较（btrfs 子卷的 `st_dev` 与此不同）。
        dev: String,
        /// 挂载根在其文件系统内部的路径（第 4 字段）。
        root: PathBuf,
        /// 挂载点，相对进程根目录（第 5 字段）。
        point: PathBuf,
    }

    /// 单次运行的只读挂载快照。
    #[derive(Debug)]
    pub struct MountView {
        mounts: Vec<Mount>,
    }

    impl MountView {
        pub fn load() -> Result<Self, String> {
            let bytes =
                std::fs::read(SOURCE).map_err(|err| format!("读取 {SOURCE} 失败: {err}"))?;
            Self::parse(&bytes)
        }

        /// 解析 mountinfo。任何一行无法解析都使整体失败：损坏的一行可能恰好隐藏一个别名。
        pub fn parse(bytes: &[u8]) -> Result<Self, String> {
            let mut mounts: Vec<Mount> = Vec::new();
            let mut lines: Vec<&[u8]> = bytes.split(|b| *b == b'\n').collect();
            if lines.last().is_some_and(|last| last.is_empty()) {
                lines.pop();
            }
            for (index, line) in lines.iter().enumerate() {
                let mount = parse_line(line)
                    .map_err(|why| format!("{SOURCE} 第 {} 行无法解析: {why}", index + 1))?;
                if mounts.iter().any(|known| known.id == mount.id) {
                    return Err(format!("{SOURCE} 中挂载 ID {} 重复", mount.id));
                }
                mounts.push(mount);
            }
            let view = Self { mounts };
            view.resolve(Path::new("/"))
                .map_err(|why| format!("{SOURCE} 无法确定根挂载: {why}"))?;
            Ok(view)
        }

        /// 与 `path` 的内部路径存在包含关系的其他可见挂载（同设备号，挂载根与内部路径互为分量前缀）。
        ///
        /// 供发现阶段在遍历之前推导受保护范围：这些挂载的入口若位于排除路径或带豁免标记的目录之下，
        /// 则 `covers` 子树是同一内容的受保护入口；`alias` 是被扫描路径自身经该挂载可达的另一入口，
        /// 供入口核验使用。被遮盖或位于其他挂载之下的位置不可经本挂载到达，不产生关系。
        /// 只读取快照，不访问文件系统。返回错误表示无法可靠判断（挂载树有歧义、路径含 `.` 或 `..`）。
        pub fn related(&self, path: &Path) -> Result<Relations, String> {
            let (me, inner) = self.locate(path)?;
            let mut found: Vec<Related> = Vec::new();
            for other in &self.mounts {
                if other.id == me.id || other.dev != me.dev {
                    continue;
                }
                let inside = other
                    .root
                    .strip_prefix(&inner)
                    .ok()
                    .map(|rel| join_rel(path, rel));
                let alias = inner
                    .strip_prefix(&other.root)
                    .ok()
                    .map(|below| join_rel(&other.point, below));
                let covers = match (&inside, &alias) {
                    (Some(covers), _) => covers.clone(),
                    (None, Some(_)) => path.to_path_buf(),
                    (None, None) => continue,
                };
                if self.resolve(&other.point)?.id != other.id
                    || (covers != path && self.resolve(&covers)?.id != me.id)
                {
                    continue;
                }
                // 被后挂载的内容遮盖，或位于其内部另一挂载之下：该入口不是经此挂载可达的路径。
                let alias = match alias {
                    Some(entry) if self.resolve(&entry)?.id == other.id => Some(entry),
                    _ => None,
                };
                // 挂载 ID 在解析时已保证唯一，每个挂载在本循环中至多产生一条关系，无需再去重。
                found.push(Related {
                    mount: other.id,
                    point: other.point.clone(),
                    covers,
                    alias,
                });
            }
            // 排序只为输出稳定；任何结论都不依赖这个顺序（保护证据按语义合并，见 shield::Verdict）。
            found.sort_by(|a, b| (&a.point, &a.covers).cmp(&(&b.point, &b.covers)));
            Ok(Relations {
                mount: Some(me.id),
                entries: found,
            })
        }

        /// 路径所在的可见挂载与路径在其文件系统内的内部路径。
        fn locate(&self, path: &Path) -> Result<(&Mount, PathBuf), String> {
            if path.components().any(|part| {
                matches!(
                    part,
                    std::path::Component::ParentDir | std::path::Component::CurDir
                )
            }) {
                return Err("路径含 . 或 .. 分量，无法与挂载点做分量比较".into());
            }
            let me = self.resolve(path)?;
            let rel = path
                .strip_prefix(&me.point)
                .map_err(|_| "路径不在其挂载点之下".to_string())?;
            Ok((me, join_rel(&me.root, rel)))
        }

        /// 与内核路径解析相同的方式，自根挂载逐级向下找到包含 `path` 的可见挂载。
        fn resolve(&self, path: &Path) -> Result<&Mount, String> {
            let mut current = self.top_at_root()?;
            let mut steps = 0;
            loop {
                steps += 1;
                if steps > self.mounts.len() + 1 {
                    return Err("挂载树存在环".into());
                }
                // 同一挂载点上后挂载的在上层。
                if let Some(over) = self.over(current) {
                    current = over;
                    continue;
                }
                let mut next: Option<&Mount> = None;
                for child in &self.mounts {
                    if child.parent != current.id
                        || child.point == current.point
                        || !child.point.starts_with(&current.point)
                        || !path.starts_with(&child.point)
                    {
                        continue;
                    }
                    match next {
                        Some(best) if best.point == child.point => {
                            return Err(format!(
                                "挂载 ID {} 与 {} 在同一父挂载的同一挂载点，无法确定可见者",
                                best.id, child.id
                            ));
                        }
                        Some(best)
                            if best.point.components().count()
                                <= child.point.components().count() => {}
                        _ => next = Some(child),
                    }
                }
                match next {
                    Some(child) => current = child,
                    None => return Ok(current),
                }
            }
        }

        /// 直接叠在 `mount` 同一挂载点之上的挂载。
        fn over(&self, mount: &Mount) -> Option<&Mount> {
            self.mounts
                .iter()
                .find(|other| other.parent == mount.id && other.point == mount.point)
        }

        fn top_at_root(&self) -> Result<&Mount, String> {
            let at_root: Vec<&Mount> = self
                .mounts
                .iter()
                .filter(|mount| mount.point == Path::new("/"))
                .collect();
            let tops: Vec<&Mount> = at_root
                .iter()
                .copied()
                .filter(|mount| !at_root.iter().any(|other| other.parent == mount.id))
                .collect();
            match tops.as_slice() {
                [only] => Ok(*only),
                [] => Err("没有挂载点为 / 的挂载".into()),
                _ => Err("存在多个未被覆盖的 / 挂载".into()),
            }
        }
    }

    fn join_rel(base: &Path, rel: &Path) -> PathBuf {
        if rel.as_os_str().is_empty() {
            base.to_path_buf()
        } else {
            base.join(rel)
        }
    }

    /// 解析一条记录。格式见 proc_pid_mountinfo(5)：
    /// `ID 父ID 主:次 根 挂载点 挂载选项 [可选字段…] - 文件系统类型 来源 超级块选项`。
    /// 必需字段缺失（含记录被截断）一律失败；可选字段数量不固定，内容不解释，只要求非空。
    /// 超级块选项之后的多余字段不拒绝（未知但合法的扩展不应使正常挂载失败）。
    fn parse_line(line: &[u8]) -> Result<Mount, String> {
        const REQUIRED_BEFORE_OPTIONAL: usize = 6;
        let fields: Vec<&[u8]> = line.split(|b| *b == b' ').collect();
        let separator = fields
            .iter()
            .skip(REQUIRED_BEFORE_OPTIONAL)
            .position(|field| *field == b"-")
            .map(|index| index + REQUIRED_BEFORE_OPTIONAL)
            .ok_or("分隔符 - 之前的必需字段不足或缺少分隔符")?;
        if fields[..REQUIRED_BEFORE_OPTIONAL]
            .iter()
            .chain(&fields[REQUIRED_BEFORE_OPTIONAL..separator])
            .any(|field| field.is_empty())
        {
            return Err("分隔符之前存在空字段".into());
        }
        // 分隔符之后必须有文件系统类型、来源与超级块选项三个字段；类型与超级块选项不会为空。
        match &fields[separator + 1..] {
            [fstype, _source, superblock_options, ..]
                if !fstype.is_empty() && !superblock_options.is_empty() => {}
            _ => return Err("分隔符之后缺少文件系统类型、来源或超级块选项".into()),
        }
        let number = |field: &[u8], what: &str| -> Result<u64, String> {
            std::str::from_utf8(field)
                .ok()
                .and_then(|text| text.parse::<u64>().ok())
                .ok_or_else(|| format!("{what} 不是数字"))
        };
        let dev = std::str::from_utf8(fields[2])
            .ok()
            .and_then(|text| text.split_once(':'))
            .filter(|(major, minor)| {
                !major.is_empty()
                    && !minor.is_empty()
                    && major.bytes().all(|b| b.is_ascii_digit())
                    && minor.bytes().all(|b| b.is_ascii_digit())
            })
            .map(|_| String::from_utf8_lossy(fields[2]).into_owned())
            .ok_or("设备号格式不是 major:minor")?;
        let root = decode_path(fields[3])?;
        let point = decode_path(fields[4])?;
        if !root.is_absolute() || !point.is_absolute() {
            return Err("挂载根或挂载点不是绝对路径".into());
        }
        Ok(Mount {
            id: number(fields[0], "挂载 ID")?,
            parent: number(fields[1], "父挂载 ID")?,
            dev,
            root,
            point,
        })
    }

    /// 还原 mountinfo 的八进制转义（`\040` 空格、`\011` 制表、`\012` 换行、`\134` 反斜杠等），
    /// 结果按原始字节保留，不要求是 UTF-8。
    fn decode_path(raw: &[u8]) -> Result<PathBuf, String> {
        let mut out: Vec<u8> = Vec::with_capacity(raw.len());
        let mut index = 0;
        while index < raw.len() {
            if raw[index] != b'\\' {
                out.push(raw[index]);
                index += 1;
                continue;
            }
            let digits = raw
                .get(index + 1..index + 4)
                .filter(|digits| digits.iter().all(|d| (b'0'..=b'7').contains(d)))
                .ok_or("路径中的反斜杠不是三位八进制转义")?;
            let value = digits
                .iter()
                .fold(0u32, |acc, d| acc * 8 + u32::from(d - b'0'));
            out.push(u8::try_from(value).map_err(|_| "八进制转义超出一个字节")?);
            index += 4;
        }
        Ok(PathBuf::from(OsString::from_vec(out)))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        const ROOT: &str = "1 0 8:1 / / rw - ext4 /dev/sda1 rw\n";

        type TestResult = Result<(), Box<dyn std::error::Error>>;

        fn view(extra: &str) -> Result<MountView, String> {
            MountView::parse(format!("{ROOT}{extra}").as_bytes())
        }

        /// 被扫描路径经其他挂载可达的入口（`related` 的 `alias` 部分），并核对实际观察到的挂载 ID。
        fn aliases(v: &MountView, path: &Path, mount: u64) -> Result<Vec<Alias>, String> {
            let relations = v.related(path)?;
            relations.confirm_mount(mount)?;
            let mut found: Vec<Alias> = relations
                .entries
                .into_iter()
                .filter_map(|entry| entry.alias.map(|path| Alias { path }))
                .collect();
            found.sort_by(|a, b| a.path.cmp(&b.path));
            Ok(found)
        }

        struct Alias {
            path: PathBuf,
        }

        fn paths(aliases: Vec<Alias>) -> Vec<String> {
            aliases
                .into_iter()
                .map(|alias| alias.path.display().to_string())
                .collect()
        }

        #[test]
        fn a_bind_of_a_subdirectory_is_an_alias_of_its_source_and_back() -> TestResult {
            let v = view("2 1 8:1 /real/proj /alias rw - ext4 /dev/sda1 rw\n")?;
            assert_eq!(paths(aliases(&v, Path::new("/alias"), 2)?), ["/real/proj"]);
            assert_eq!(
                paths(aliases(&v, Path::new("/real/proj/target"), 1)?),
                ["/alias/target"]
            );
            assert!(aliases(&v, Path::new("/real"), 1)?.is_empty());
            Ok(())
        }

        #[test]
        fn matching_uses_path_components_not_string_prefixes() -> TestResult {
            let v = view("2 1 8:1 /real/proj /alias rw - ext4 /dev/sda1 rw\n")?;
            // /real/proj-old 以 /real/proj 为字符串前缀，但不在其内部。
            assert!(aliases(&v, Path::new("/real/proj-old"), 1)?.is_empty());
            // /alias-2 以 /alias 为字符串前缀，但不在该挂载内部。
            assert!(aliases(&v, Path::new("/alias-2"), 1)?.is_empty());
            Ok(())
        }

        #[test]
        fn octal_escapes_spaces_and_non_utf8_bytes_are_decoded() -> TestResult {
            let mut text = Vec::new();
            text.extend_from_slice(ROOT.as_bytes());
            text.extend_from_slice(
                b"2 1 8:1 /my\\040dir/a\\011b /al\\134ias\\040x rw - ext4 /dev/sda1 rw\n",
            );
            text.extend_from_slice(b"3 1 8:1 /raw\xff\xfe /bin\\377 rw - ext4 /dev/sda1 rw\n");
            let v = MountView::parse(&text)?;
            let first = aliases(&v, Path::new("/my dir/a\tb/sub"), 1)?;
            assert_eq!(first.len(), 1);
            assert_eq!(first[0].path, Path::new("/al\\ias x/sub"));
            let raw = PathBuf::from(OsString::from_vec(b"/raw\xff\xfe/z".to_vec()));
            let second = aliases(&v, &raw, 1)?;
            assert_eq!(second.len(), 1);
            assert_eq!(second[0].path.as_os_str().as_encoded_bytes(), b"/bin\xff/z");
            Ok(())
        }

        #[test]
        fn mount_root_need_not_equal_the_scan_root_and_btrfs_style_roots_are_kept() -> TestResult {
            // 与 /@home 同文件系统的 / 挂载根是 /@：不是 /@home 的祖先，不得产生别名。
            let v = MountView::parse(
                b"1 0 0:30 /@ / rw - btrfs /dev/sda2 rw\n2 1 0:30 /@home /home rw - btrfs /dev/sda2 rw\n3 1 0:30 /@home/u/proj /alias rw - btrfs /dev/sda2 rw\n",
            )
            ?;
            assert_eq!(
                paths(aliases(&v, Path::new("/home/u/proj/target/debug"), 2)?),
                ["/alias/target/debug"]
            );
            assert!(aliases(&v, Path::new("/etc"), 1)?.is_empty());
            Ok(())
        }

        #[test]
        fn nested_binds_and_multiple_entries_give_every_visible_entry_once() -> TestResult {
            let v = view(
                "2 1 8:1 /real/proj /a rw - ext4 /dev/sda1 rw\n3 1 8:1 /real /b rw - ext4 /dev/sda1 rw\n4 2 8:1 /real/proj/sub /a/s rw - ext4 /dev/sda1 rw\n5 1 8:1 /real/proj /a2 rw - ext4 /dev/sda1 rw\n",
            )?;
            assert_eq!(
                paths(aliases(&v, Path::new("/a"), 2)?),
                ["/a2", "/b/proj", "/real/proj"]
            );
            // /a/s 是挂载 4（根 /real/proj/sub）：别名含其他入口下的对应路径，也含其父挂载 /a 下的同一目录。
            assert_eq!(
                paths(aliases(&v, Path::new("/a/s"), 4)?),
                ["/a/sub", "/a2/sub", "/b/proj/sub", "/real/proj/sub"]
            );
            Ok(())
        }

        #[test]
        fn independent_devices_are_never_aliases() -> TestResult {
            let v = view("2 1 0:50 / /real/proj rw - tmpfs tmpfs rw\n")?;
            assert!(aliases(&v, Path::new("/real/proj/target"), 2)?.is_empty());
            assert!(aliases(&v, Path::new("/real"), 1)?.is_empty());
            Ok(())
        }

        #[test]
        fn a_mount_stacked_on_the_same_point_hides_the_earlier_one() -> TestResult {
            // 挂载 3 叠在挂载 2 之上（同一挂载点，父为 2）：只有 3 可见。
            let v = view(
                "2 1 8:1 /real/proj /alias rw - ext4 /dev/sda1 rw\n3 2 0:50 / /alias rw - tmpfs tmpfs rw\n",
            )?;
            assert!(aliases(&v, Path::new("/real/proj"), 1)?.is_empty());
            assert!(aliases(&v, Path::new("/alias/x"), 3)?.is_empty());
            let err = aliases(&v, Path::new("/alias/x"), 2)
                .err()
                .ok_or("应当失败")?;
            assert!(err.contains("不一致"), "{err}");
            Ok(())
        }

        #[test]
        fn a_mount_below_a_shadowing_mount_point_is_not_reachable() -> TestResult {
            // /alias 先挂载（2），之后在其上一层 /top 覆盖了 tmpfs（3）。/top/inner 不再可达。
            let v = view(
                "2 1 8:1 /real/proj /top/inner rw - ext4 /dev/sda1 rw\n3 1 0:50 / /top rw - tmpfs tmpfs rw\n",
            )?;
            // 挂载 2 被 3 遮盖：真实目录 /real/proj 不再有可见的别名。
            assert!(aliases(&v, Path::new("/real/proj"), 1)?.is_empty());
            Ok(())
        }

        #[test]
        fn inconsistent_observation_is_an_error_not_an_empty_answer() -> TestResult {
            let v = view("2 1 8:1 /real/proj /alias rw - ext4 /dev/sda1 rw\n")?;
            assert!(aliases(&v, Path::new("/alias"), 1).is_err());
            assert!(aliases(&v, Path::new("/real/proj"), 2).is_err());
            assert!(aliases(&v, Path::new("/real/../etc"), 1).is_err());
            Ok(())
        }

        #[test]
        fn corrupt_or_incomplete_input_fails_as_a_whole() -> TestResult {
            for bad in [
                "garbage\n",
                "2 1 8:1 /a /b rw ext4 /dev/sda1 rw\n",
                "x 1 8:1 /a /b rw - ext4 src rw\n",
                "2 1 8-1 /a /b rw - ext4 src rw\n",
                "2 1 8:1 a /b rw - ext4 src rw\n",
                "2 1 8:1 /a /b\\04 rw - ext4 src rw\n",
                "2 1 8:1 /a /b\\999 rw - ext4 src rw\n",
                "2 1 8:1 /a /b rw - \n",
                // 重复的挂载 ID。
                "1 0 8:1 / /x rw - ext4 src rw\n",
            ] {
                let text = format!("{ROOT}{bad}");
                assert!(MountView::parse(text.as_bytes()).is_err(), "{bad:?}");
            }
            // 空输入与只有空行：没有任何挂载，不得当作“没有别名”。
            assert!(MountView::parse(b"").is_err());
            assert!(MountView::parse(b"\n").is_err());
            // 缺少 / 挂载。
            assert!(MountView::parse(b"2 1 8:1 /a /b rw - ext4 src rw\n").is_err());
            Ok(())
        }

        #[test]
        fn ambiguous_visibility_is_an_error() -> TestResult {
            let v = view(
                "2 1 8:1 /a /m rw - ext4 /dev/sda1 rw\n3 1 8:1 /b /m rw - ext4 /dev/sda1 rw\n",
            )?;
            assert!(aliases(&v, Path::new("/m/x"), 2).is_err());
            Ok(())
        }

        fn covers(related: Vec<Related>) -> Vec<(String, String)> {
            related
                .into_iter()
                .map(|r| {
                    (
                        r.point.display().to_string(),
                        r.covers.display().to_string(),
                    )
                })
                .collect()
        }

        #[test]
        fn related_finds_sources_inside_and_around_a_scanned_path() -> TestResult {
            // 挂载 2：根 /real/proj/target/debug/deps，入口 /guard/alias（源在被扫描路径 /real 之内）。
            // 挂载 3：根 /real，入口 /mirror（被扫描路径 /real/proj 位于它之内）。
            let v = view(
                "2 1 8:1 /real/proj/target/debug/deps /guard/alias rw - ext4 /dev/sda1 rw\n3 1 8:1 /real /mirror rw - ext4 /dev/sda1 rw\n",
            )?;
            assert_eq!(
                covers(v.related(Path::new("/real"))?.entries),
                [
                    ("/guard/alias".into(), "/real/proj/target/debug/deps".into()),
                    ("/mirror".into(), "/real".into()),
                ]
            );
            assert_eq!(
                covers(v.related(Path::new("/real/proj"))?.entries),
                [
                    ("/guard/alias".into(), "/real/proj/target/debug/deps".into()),
                    ("/mirror".into(), "/real/proj".into()),
                ]
            );
            // 路径与所有挂载根都不相交：没有关系。
            assert!(v.related(Path::new("/other"))?.entries.is_empty());
            Ok(())
        }

        #[test]
        fn related_uses_components_devices_and_visibility() -> TestResult {
            // /real/proj-old 不是 /real/proj 的内部；另一设备的挂载无关；被遮盖的入口与位置不产生关系。
            let v = view(
                "2 1 8:1 /real/proj-old /a rw - ext4 /dev/sda1 rw\n3 1 0:50 /real/proj /b rw - tmpfs t rw\n4 1 8:1 /real/proj/sub /c rw - ext4 /dev/sda1 rw\n5 4 0:60 / /c rw - tmpfs t rw\n6 1 8:1 /real/proj/other /d rw - ext4 /dev/sda1 rw\n7 1 0:61 / /real/proj/other rw - tmpfs t rw\n",
            )?;
            // 4 被叠在同一挂载点上的 5 遮盖（入口不可见）；6 的源位置 /real/proj/other 被 7 遮盖（路径不可达）。
            let found = covers(v.related(Path::new("/real/proj"))?.entries);
            assert_eq!(found, [] as [(String, String); 0], "{found:?}");
            Ok(())
        }

        #[test]
        fn related_lists_multiple_entries_of_one_source_and_keeps_btrfs_roots() -> TestResult {
            let v = MountView::parse(
                b"1 0 0:30 /@ / rw - btrfs /dev/sda2 rw\n2 1 0:30 /@home /home rw - btrfs /dev/sda2 rw\n3 1 0:30 /@home/u/proj /g/a1 rw - btrfs /dev/sda2 rw\n4 1 0:30 /@home/u/proj /g/a2 rw - btrfs /dev/sda2 rw\n",
            )?;
            assert_eq!(
                covers(v.related(Path::new("/home/u"))?.entries),
                [
                    ("/g/a1".into(), "/home/u/proj".into()),
                    ("/g/a2".into(), "/home/u/proj".into()),
                ]
            );
            Ok(())
        }

        #[test]
        fn related_handles_escapes_and_non_utf8_paths() -> TestResult {
            let mut text = Vec::new();
            text.extend_from_slice(ROOT.as_bytes());
            text.extend_from_slice(
                b"2 1 8:1 /raw\xff/my\\040proj /g\\040a rw - ext4 /dev/sda1 rw\n",
            );
            let v = MountView::parse(&text)?;
            let scanned = PathBuf::from(OsString::from_vec(b"/raw\xff".to_vec()));
            let found = v.related(&scanned)?.entries;
            assert_eq!(found.len(), 1);
            assert_eq!(found[0].point, Path::new("/g a"));
            assert_eq!(
                found[0].covers.as_os_str().as_encoded_bytes(),
                b"/raw\xff/my proj"
            );
            Ok(())
        }

        #[test]
        fn truncated_and_incomplete_records_are_rejected_as_a_whole() -> TestResult {
            // 第四轮报告的截断记录，以及分隔符之前、之后缺少必需字段的各种形态。
            for bad in [
                "2 1 8:1 / /x rw - ext4\n",
                "2 1 8:1 / /x rw - ext4 src\n",
                "2 1 8:1 / /x rw - ext4 src \n",
                "2 1 8:1 / /x rw - \n",
                "2 1 8:1 / /x rw -\n",
                "2 1 8:1 / /x -\n",
                "2 1 8:1 / /x rw shared:1\n",
                "2 1 8:1 / /x rw  - ext4 src rw\n",
                "2 1 8:1 / /x rw shared:1  - ext4 src rw\n",
                "2 1 8:1 / /x  - ext4 src rw\n",
                "2 1 8:1 / - ext4 src rw\n",
                "2 1 8:1 / /x rw - ext4  \n",
            ] {
                let text = format!("{ROOT}{bad}");
                assert!(
                    MountView::parse(text.as_bytes()).is_err(),
                    "{bad:?} 应被拒绝"
                );
            }
            Ok(())
        }

        #[test]
        fn complete_records_with_any_number_of_optional_fields_are_accepted() -> TestResult {
            // 无可选字段、多个可选字段、未知但合法的可选字段、空的来源、来源与选项之后的多余字段。
            let v = view(
                "2 1 8:1 /a /m1 rw - ext4 /dev/sda1 rw\n3 1 8:1 /a /m2 rw,nosuid shared:5 master:6 - ext4 /dev/sda1 rw,errors=remount-ro\n4 1 8:1 /a /m3 ro future-tag:9 unbindable - fuse.x none ro,user_id=0\n5 1 8:1 /a /m4 rw - ext4  rw\n6 1 8:1 /a /m5 rw - ext4 /dev/sda1 rw extra-field\n",
            )?;
            assert_eq!(v.related(Path::new("/a"))?.entries.len(), 5);
            Ok(())
        }

        #[test]
        fn a_linux_snapshot_always_carries_a_mount_id_even_without_any_alias() -> TestResult {
            let v = view("")?;
            let relations = v.related(Path::new("/a"))?;
            assert!(relations.entries.is_empty());
            relations.confirm_mount(1)?;
            for wrong in [0, 2, 18484] {
                let why = relations
                    .confirm_mount(wrong)
                    .err()
                    .ok_or("没有别名时挂载 ID 不一致也必须被拒绝")?;
                assert!(why.contains("与实际观察不一致"), "{why}");
            }
            Ok(())
        }

        #[test]
        fn a_platform_without_a_snapshot_is_not_applicable_rather_than_a_mount_id() -> TestResult {
            let none = Relations::without_snapshot();
            assert!(none.entries.is_empty());
            for any in [0, 1, 18484] {
                none.confirm_mount(any)?;
            }
            // 不适用与“快照中的 ID 为 0”是两回事。
            assert!(none.clone().with_mount(0).confirm_mount(18484).is_err());
            Ok(())
        }

        #[test]
        fn the_real_mountinfo_of_this_process_parses_and_describes_the_root() -> TestResult {
            let v = MountView::load()?;
            let id = crate::platform::mount_id(Path::new("/"))?;
            assert_eq!(v.resolve(Path::new("/"))?.id, id);
            Ok(())
        }
    }
}

#[cfg(all(test, not(target_os = "linux")))]
mod tests {
    use std::path::Path;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn non_linux_has_no_alias_protection() -> TestResult {
        let view = super::load()?;
        assert!(view.related(Path::new("/"))?.entries.is_empty());
        Ok(())
    }

    /// 没有挂载快照的平台不比较挂载 ID：本平台实际观察到的值与 0 都不构成不一致。
    /// 不断言实际观察值的取值范围（卷序列号是否非零不是产品条件）；仅通过目标静态检查，未原生运行。
    #[test]
    fn non_linux_never_compares_a_snapshot_mount_id() -> TestResult {
        let dir = tempfile::tempdir()?;
        let actual = crate::platform::mount_id(dir.path())?;
        let relations = super::load()?.related(dir.path())?;
        relations.confirm_mount(actual)?;
        relations.confirm_mount(0)?;
        Ok(())
    }
}
