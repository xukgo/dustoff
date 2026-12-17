//! 本轮的保护判断：发现与评估共用的、已准备完成的只读保护依据。
//!
//! 职责（唯一权威归属，见 docs/design/discovery.md#保护证据的合并与归属）：
//! - 保护证据的类型与合并语义（[`Verdict`]：豁免标记 > 无法核验 > 排除，按“取最大”合并，与顺序无关）；
//! - 本轮文件系统观察：排除路径与扫描根的对象身份、经绑定挂载的另一入口传递的保护范围；
//! - 由外向内的入口核验（[`Guard::gate`]）、保护判断（[`Guard::protection`]）与独立扫描根判断。
//!
//! 生命周期：配置快照（[`Snapshot`]）始终不可变。保护依据只能经 [`Admitted::admit`]（配置准入）与
//! [`Admitted::prepare`]（取得挂载快照后推导传递）两步得到 [`Guard`]：任何一步失败都不会产生可用于发现或评估的
//! 半成品，也没有“尚未准备”与“确认没有保护”共用同一个空集合的状态。`Guard` 只存在于一轮之内，
//! 不跨轮复用授权结论；发现与评估使用同一个 `Guard`。
//!
//! 排除路径与豁免标记按词法路径和祖先目录判定。同一目录对象经绑定挂载有多个入口时，受保护的是某个入口所在的树，
//! 而发现与评估可能从另一个入口一侧递归抵达同一对象，沿途没有跨挂载，因此仅靠入口核验无法识别。
//! 遍历之前，用单轮挂载快照把“受保护入口所对应的内容”翻译成被扫描树内的词法路径，之后与普通排除路径一样
//! 按路径分量前缀处理，不需要逐目录读取挂载表。
//!
//! 边界：推导出的路径只是保护用的候选，不是已证明的对象身份，也不进入受保护目录去核验
//! （误剪枝只会多保护，不会少保护）；只覆盖已配置范围，不向配置范围之外扩展标记搜索；
//! 合并只使用已经可以合法取得的证据，不为发现更强的保护而进入已剪枝的目录；
//! 无法确定某个入口是否受保护时，其覆盖范围内的路径按“无法核验”处理，不得当作无冲突。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};

use crate::config::Snapshot;
use crate::mounts::{MountView, Relations};
use crate::platform::{self, FileIdentity};

/// 保护类别。决定候选内部与候选本身的处理（docs/design/cleanup-safety.md#选择性清理与豁免标记）：
/// 排除路径保留子树、选择性清理；豁免标记使整个候选免于清理。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cause {
    Excluded,
    Marker,
}

/// 一次保护命中：类别与说明。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub cause: Cause,
    pub why: String,
}

impl Hit {
    pub fn excluded() -> Self {
        Self {
            cause: Cause::Excluded,
            why: "位于全局排除路径下".into(),
        }
    }

    pub fn marker() -> Self {
        Self {
            cause: Cause::Marker,
            why: "沿途存在豁免标记".into(),
        }
    }
}

/// 某个词法路径子树上的一份保护证据。
///
/// 变体顺序即强度顺序（派生的 `Ord` 先比变体、再比说明文字）：
/// 豁免标记（整个候选免于清理）> 无法核验（故障）> 排除（保留子树、选择性清理）。
/// 多份证据按“取最大”合并：`merge` 满足交换律、结合律、幂等，且单调（新增证据不会降低已成立的保护）；
/// 说明文字只在同类时参与比较，使结果与证据出现的先后无关。
///
/// 无法核验不是普通的保护等级：它保留故障语义（调用方得到错误而不是命中），
/// 且高于排除——存在已确认的局部保护，不代表其余范围可以放行；
/// 但低于豁免标记——整个候选已确认不得清理时，不需要也不应为补齐证据去核验。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Verdict {
    /// 已确认被排除。
    Excluded(String),
    /// 无法确定受保护入口是否真的受保护：该子树内的路径按无法核验处理。
    Unverified(String),
    /// 已确认带豁免标记。
    Marker(String),
}

impl Verdict {
    pub fn merge(self, other: Self) -> Self {
        self.max(other)
    }

    /// 合并任意多份证据；没有证据返回 `None`。
    pub fn merge_all(evidence: impl IntoIterator<Item = Self>) -> Option<Self> {
        evidence.into_iter().reduce(Self::merge)
    }

    /// 已确认的保护返回命中；无法核验保留为错误原因。
    pub fn into_result(self) -> Result<Hit, String> {
        match self {
            Self::Excluded(why) => Ok(Hit {
                cause: Cause::Excluded,
                why,
            }),
            Self::Marker(why) => Ok(Hit {
                cause: Cause::Marker,
                why,
            }),
            Self::Unverified(reason) => Err(reason),
        }
    }
}

impl From<Hit> for Verdict {
    fn from(hit: Hit) -> Self {
        match hit.cause {
            Cause::Excluded => Self::Excluded(hit.why),
            Cause::Marker => Self::Marker(hit.why),
        }
    }
}

/// 被扫描树内一个词法路径子树的保护证据（同一路径的多份证据已合并）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shield {
    pub path: PathBuf,
    pub verdict: Verdict,
}

/// 入口核验结果。
pub enum Gate {
    Open,
    /// 按策略剪枝（全局排除或豁免标记）。
    Pruned(Hit),
    /// 入口（或其祖先）不存在：位置已证明不含任何内容。
    Missing,
    /// 沿途为符号链接或连接点，或无法读取：边界与真实位置无法证明，不进入。
    Unverifiable(String),
}

/// 配置准入失败。两类都是整体失败（退出码 1），在任何扫描之前返回。
#[derive(Debug)]
pub enum AdmitError {
    /// 无法建立排除边界（排除路径的身份无法读取）。
    Boundary(String),
    /// 扫描根不被准入（主目录、文件系统根，或身份无法核验）。
    ScanRoot(String),
}

/// 已通过配置准入、尚未取得挂载快照的保护依据。不提供任何保护判断：只能经 [`Admitted::prepare`] 得到可用的 [`Guard`]。
#[derive(Debug)]
pub struct Admitted<'a>(Guard<'a>);

/// 本轮发现与评估共用的只读保护依据。
#[derive(Debug)]
pub struct Guard<'a> {
    snap: &'a Snapshot,
    /// 排除路径解析得到的对象身份，识别经符号链接、别名到达的同一目录；不存在的排除路径仅保留词法匹配。
    exclude_ids: HashSet<FileIdentity>,
    /// 已通过入口核验的扫描根的目录对象身份（仅配置多个根时）。独立根的保护按对象身份而不只按词法路径。
    root_ids: HashSet<FileIdentity>,
    /// 经绑定挂载的另一入口传递的保护范围（同一路径的证据已合并，按路径排序）。
    shields: Vec<Shield>,
    /// 每个扫描根在挂载快照中的关系，或无法推导的原因；入口别名核验与保护传递共用这一次推导。
    relations: Vec<(PathBuf, Result<Relations, String>)>,
}

impl<'a> Admitted<'a> {
    /// 配置准入：解析排除路径的身份（无法读取即失败，不得在不完整的排除下继续），
    /// 并按扫描根准入规则核验每个根（api-contract.md#扫描根准入）。
    ///
    /// 禁止为核验等价性跟随链接：沿途任一分量为链接、连接点、被排除、带豁免标记或无法读取的根
    /// 不在此解析，由发现阶段按“位置无法核实”隔离。对象身份只对未经链接到达的根比较，
    /// 因此仍能识别同一对象的其他入口（例如绑定挂载）。
    pub fn admit(snap: &'a Snapshot) -> Result<Self, AdmitError> {
        let mut exclude_ids = HashSet::new();
        for path in &snap.exclude_paths {
            match platform::identity_resolved(path) {
                Ok(id) => {
                    exclude_ids.insert(id);
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => {
                    return Err(AdmitError::Boundary(format!(
                        "无法读取排除路径 {}: {err}",
                        path.display()
                    )));
                }
            }
        }
        let mut guard = Guard {
            snap,
            exclude_ids,
            root_ids: HashSet::new(),
            shields: Vec::new(),
            relations: Vec::new(),
        };
        guard.root_ids = guard.admit_roots().map_err(AdmitError::ScanRoot)?;
        Ok(Self(guard))
    }

    /// 取得本轮挂载快照后推导保护传递，得到可用的保护依据。
    ///
    /// 对每个扫描根，一次性推导挂载关系（或失败原因）：找出挂载根与其内部路径互为前缀的其他同设备可见挂载。
    /// 每个挂载入口按与普通入口相同的由外向内核验判定（每个挂载只核验一次）；受保护时其覆盖的词法路径成为保护范围。
    /// 同一路径的多份证据（多个入口、多个根）按 [`Verdict::merge`] 合并，结果与挂载顺序、入口名称顺序、根顺序都无关。
    /// 无法推导的根保留失败原因，由发现阶段记为该根的局部故障，不会因为推导失败而默认无保护。
    pub fn prepare(self, view: &MountView) -> Guard<'a> {
        let mut guard = self.0;
        let snap = guard.snap;
        let mut entry_verdicts: HashMap<u64, Option<Verdict>> = HashMap::new();
        let mut merged: BTreeMap<PathBuf, Verdict> = BTreeMap::new();
        let mut relations = Vec::with_capacity(snap.scan_roots.len());
        for root in &snap.scan_roots {
            let related = view.related(root);
            for entry in related.iter().flat_map(|found| &found.entries) {
                let verdict = entry_verdicts
                    .entry(entry.mount)
                    .or_insert_with(|| guard.verdict_of_entry(&entry.point))
                    .clone();
                if let Some(verdict) = verdict {
                    merged
                        .entry(entry.covers.clone())
                        .and_modify(|known| *known = known.clone().merge(verdict.clone()))
                        .or_insert(verdict);
                }
            }
            relations.push((root.clone(), related));
        }
        guard.shields = merged
            .into_iter()
            .map(|(path, verdict)| Shield { path, verdict })
            .collect();
        guard.relations = relations;
        guard
    }
}

impl<'a> Guard<'a> {
    /// 本轮的不可变配置。
    pub fn config(&self) -> &'a Snapshot {
        self.snap
    }

    /// 扫描根在挂载快照中的关系；`Err` 为无法推导的原因。不是配置内的根返回 `None`。
    pub fn relations(&self, root: &Path) -> Option<&Result<Relations, String>> {
        self.relations
            .iter()
            .find(|(known, _)| known == root)
            .map(|(_, relations)| relations)
    }

    #[cfg(all(test, target_os = "linux"))]
    pub fn shields(&self) -> &[Shield] {
        &self.shields
    }

    /// 测试专用：以给定的保护范围构造（不经挂载快照）。
    #[cfg(all(test, target_os = "linux"))]
    pub fn with_shields(snap: &'a Snapshot, shields: Vec<Shield>) -> Self {
        Self {
            snap,
            exclude_ids: HashSet::new(),
            root_ids: HashSet::new(),
            shields,
            relations: Vec::new(),
        }
    }

    /// 测试专用：覆盖某个扫描根的挂载关系推导结果。
    #[cfg(all(test, target_os = "linux"))]
    pub fn with_relations(mut self, root: &Path, relations: Result<Relations, String>) -> Self {
        self.relations.retain(|(known, _)| known != root);
        self.relations.push((root.to_path_buf(), relations));
        self
    }

    /// 路径是否是某个独立扫描根：词法路径相同，或（对目录）目录对象身份相同，
    /// 后者识别同一目录对象的其他入口，例如绑定挂载。读取身份失败返回错误，调用方不得当作“不是”。
    pub fn is_scan_root(&self, path: &Path) -> io::Result<bool> {
        if self.snap.scan_roots.iter().any(|root| root == path) {
            return Ok(true);
        }
        if self.root_ids.is_empty() {
            return Ok(false);
        }
        Ok(self.root_ids.contains(&platform::identity_at(path)?))
    }

    /// 保护判断：全局排除路径、经绑定挂载的另一入口传递的保护范围（均按路径分量前缀，`archive` 不影响 `archive-old`），
    /// 或（排除路径已存在时）对象身份匹配，使经别名到达的同一目录同样被排除。
    ///
    /// 同一路径的多份保护证据按 [`Verdict::merge`] 合并，不取首个命中，结果与证据的来源和先后无关。
    /// 命中返回保护类别与说明：排除路径保留子树，豁免标记使整个候选免于清理，见 [`Hit`]。
    /// 读取身份失败、或保护范围无法确认，返回错误：它们是无法核验的局部故障，不是“已确认被排除”，
    /// 也不是“已确认无冲突”。调用方须按各自语义报告故障并停止，不得当作正常的排除剪枝。
    pub fn protection(&self, path: &Path) -> io::Result<Option<Hit>> {
        let lexical = self.lexical_verdict(path);
        // 已有词法证据时，对象身份至多再给出排除（强度最低），不会改变合并结果，也就不必为它访问文件系统。
        if lexical.is_none() && self.excluded_by_identity(path)? {
            return Ok(Some(Hit::excluded()));
        }
        lexical
            .map(Verdict::into_result)
            .transpose()
            .map_err(io::Error::other)
    }

    /// 候选内部的保护判断：在 [`Guard::protection`] 之上，命中排除的路径若其子树内还有更强的保护证据
    /// （豁免标记、无法核验），按更强者处理——整个候选免于清理或判为无法核验，而不是只保留该子树。
    /// 只读取已推导的证据，不进入该子树。
    pub fn protection_within_candidate(&self, path: &Path) -> io::Result<Option<Hit>> {
        let Some(hit) = self.protection(path)? else {
            return Ok(None);
        };
        if hit.cause != Cause::Excluded {
            return Ok(Some(hit));
        }
        let inside = self
            .shields
            .iter()
            .filter(|shield| shield.path.starts_with(path))
            .map(|shield| shield.verdict.clone());
        Verdict::merge_all(std::iter::once(hit.into()).chain(inside))
            .map(Verdict::into_result)
            .transpose()
            .map_err(io::Error::other)
    }

    /// 只比较路径、不访问文件系统的保护证据：全部命中的排除路径与保护范围合并为一份。
    fn lexical_verdict(&self, path: &Path) -> Option<Verdict> {
        let excluded = self
            .snap
            .exclude_paths
            .iter()
            .any(|excluded| path.starts_with(excluded))
            .then(|| Verdict::from(Hit::excluded()));
        let shielded = self
            .shields
            .iter()
            .filter(|shield| path.starts_with(&shield.path))
            .map(|shield| shield.verdict.clone());
        Verdict::merge_all(excluded.into_iter().chain(shielded))
    }

    /// 读取 `path` 自身的元数据与身份（不跟随链接），调用方须已核验其父级。读取失败返回错误。
    fn excluded_by_identity(&self, path: &Path) -> io::Result<bool> {
        if self.exclude_ids.is_empty() {
            return Ok(false);
        }
        match platform::symlink_meta_opt(path)? {
            Some(_) => Ok(self.exclude_ids.contains(&platform::identity_at(path)?)),
            None => Ok(false),
        }
    }

    /// 检查入口。入口自身或其沿途目录被排除/带豁免标记时为 `Pruned`。
    ///
    /// 由外向内逐级核验（顺序固定：词法保护 → 读取该级自身元数据并拒绝链接或连接点 → 对象身份排除 →
    /// 最外层配置根内的豁免标记）；任一级不通过即返回，不再读取更深的分量，因此被排除、带标记或为链接的目录之下
    /// 的任何内容都不会被访问。豁免标记只从覆盖该入口的最外层配置根起查找，不向其之外查找。
    /// 在最外层的失败节点处停止后，与入口自身的词法证据（不访问文件系统）合并：先命中的较弱保护不降级较强的保护。
    pub fn gate(&self, root: &Path) -> Gate {
        let gate = self.walk_gate(root);
        let Some(lexical) = self.lexical_verdict(root) else {
            return gate;
        };
        let stopped = match gate {
            Gate::Open => return Gate::Open,
            Gate::Pruned(hit) => Verdict::from(hit),
            Gate::Unverifiable(reason) => Verdict::Unverified(reason),
            Gate::Missing => lexical.clone(),
        };
        match stopped.merge(lexical).into_result() {
            Ok(hit) => Gate::Pruned(hit),
            Err(reason) => Gate::Unverifiable(reason),
        }
    }

    fn walk_gate(&self, root: &Path) -> Gate {
        let snap = self.snap;
        let outer = snap
            .scan_roots
            .iter()
            .filter(|candidate| root.starts_with(candidate))
            .min_by_key(|candidate| candidate.components().count())
            .map(PathBuf::as_path)
            .unwrap_or(root);
        let mut nodes: Vec<&Path> = root.ancestors().collect();
        nodes.reverse();
        for node in nodes {
            match self.lexical_verdict(node).map(Verdict::into_result) {
                Some(Ok(hit)) => return Gate::Pruned(hit),
                Some(Err(reason)) => return Gate::Unverifiable(reason),
                None => {}
            }
            match platform::link_kind_at(node) {
                Ok(None) => {}
                Ok(Some(_)) if node == root => {
                    return Gate::Unverifiable(
                        "扫描根不是普通目录（为符号链接或连接点），无法核实边界".into(),
                    );
                }
                Ok(Some(_)) => {
                    return Gate::Unverifiable(format!(
                        "沿途 {} 为符号链接或连接点，无法核实排除与豁免边界",
                        crate::display::show_path(node)
                    ));
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => return Gate::Missing,
                Err(err) => {
                    return Gate::Unverifiable(format!(
                        "无法读取沿途路径 {}: {err}",
                        crate::display::show_path(node)
                    ));
                }
            }
            match self.excluded_by_identity(node) {
                Ok(true) => return Gate::Pruned(Hit::excluded()),
                Ok(false) => {}
                Err(err) => {
                    return Gate::Unverifiable(format!(
                        "无法核验沿途 {} 的排除身份: {err}",
                        crate::display::show_path(node)
                    ));
                }
            }
            if node.starts_with(outer) {
                match marker_present_any(node, snap) {
                    Ok(true) => return Gate::Pruned(Hit::marker()),
                    Ok(false) => {}
                    Err(reason) => return Gate::Unverifiable(reason),
                }
            }
        }
        Gate::Open
    }

    /// 挂载入口自身的保护证据：`None` 表示已确认不受保护。
    fn verdict_of_entry(&self, point: &Path) -> Option<Verdict> {
        let shown = crate::display::show_path(point);
        match self.gate(point) {
            Gate::Open => None,
            Gate::Pruned(hit) => Some(
                Hit {
                    cause: hit.cause,
                    why: format!("经绑定挂载的另一入口 {shown} 受保护（{}）", hit.why),
                }
                .into(),
            ),
            Gate::Missing => Some(Verdict::Unverified(format!(
                "挂载信息中的入口 {shown} 实际不存在，无法判断它是否受保护"
            ))),
            Gate::Unverifiable(why) => Some(Verdict::Unverified(format!(
                "无法核验挂载入口 {shown} 是否受保护: {why}"
            ))),
        }
    }

    /// 扫描根对象不得是用户主目录或文件系统根（修复 R06b，随 L-03 调整）。
    ///
    /// 与发现共用 [`Guard::gate`]：被排除、带豁免标记、为链接或不存在的入口不在此解析，
    /// 由发现阶段按各自原因处理。返回配置多个根时的根目录身份集合。
    fn admit_roots(&self) -> Result<HashSet<FileIdentity>, String> {
        let mut root_ids = HashSet::new();
        // 主目录与文件系统根由操作系统给出而非配置，可解析；无法核验时整体拒绝（失败即停止）。
        let resolved = |path: &Path| {
            platform::identity_resolved(path).map_err(|err| {
                format!(
                    "无法核验 {} 的身份，扫描根准入无法判定: {err}",
                    crate::display::show_path(path)
                )
            })
        };
        let home = match std::env::home_dir() {
            Some(home) => Some(resolved(&home)?),
            None => None,
        };
        let fs_root = resolved(Path::new(std::path::MAIN_SEPARATOR_STR))?;
        for root in &self.snap.scan_roots {
            if !matches!(self.gate(root), Gate::Open) {
                continue;
            }
            let id = platform::identity_at(root).map_err(|err| {
                format!(
                    "无法核验 {} 的身份，扫描根准入无法判定: {err}",
                    crate::display::show_path(root)
                )
            })?;
            if Some(id) == home {
                return Err(format!(
                    "{} 是用户主目录，禁止作为扫描根，请改用具体开发目录",
                    root.display()
                ));
            }
            if id == fs_root {
                return Err(format!(
                    "{} 是文件系统根目录，禁止作为扫描根",
                    root.display()
                ));
            }
            // 配置多个根时记录对象身份：独立根的保护按目录对象而不只按词法路径判定。
            if self.snap.scan_roots.len() > 1 {
                root_ids.insert(id);
            }
        }
        Ok(root_ids)
    }
}

/// 目录内是否存在任一生效豁免标记（按存在性，不读取内容）。
pub fn marker_present_any(dir: &Path, snap: &Snapshot) -> Result<bool, String> {
    for marker in &snap.ignore_markers {
        let present = platform::symlink_meta_opt(&dir.join(marker))
            .map(|meta| meta.is_some())
            .map_err(|err| format!("无法核实豁免标记 {}: {err}", dir.display()))?;
        if present {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    //! 保护证据的合并、传递的推导与效果（进程内合成快照 + 真实临时目录）。
    //! 真实绑定挂载与访问轨迹见 tests/bind_mount_roots.rs。

    use super::*;
    use crate::discovery::{DiscoveryReport, IssueKind, discover};
    use crate::mounts::MountView;
    use crate::testkit::{TestResult, bind, prepare, project, snapshot, view};
    use std::fs;

    /// 布局：`base/projects/{proj,proj2}`（两个 Cargo 项目）与 `base/guard`；
    /// 合成快照声称 `proj` 被绑定到 `guard/alias`（同设备，挂载根 = proj 的文件系统内路径）。
    struct Layout {
        _dir: tempfile::TempDir,
        base: PathBuf,
        projects: PathBuf,
        proj: PathBuf,
        guard: PathBuf,
    }

    fn layout() -> Result<Layout, Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let base = dir.path().to_path_buf();
        let (projects, guard) = (base.join("projects"), base.join("guard"));
        let proj = projects.join("proj");
        project(&proj)?;
        project(&projects.join("proj2"))?;
        fs::create_dir_all(guard.join("alias"))?;
        Ok(Layout {
            _dir: dir,
            base,
            projects,
            proj,
            guard,
        })
    }

    fn pruned_paths(report: &DiscoveryReport) -> Vec<&Path> {
        report
            .issues
            .iter()
            .filter(|issue| issue.kind == IssueKind::Pruned)
            .map(|issue| issue.path.as_path())
            .collect()
    }

    /// 准备保护依据并发现，同时返回推导出的保护范围。
    fn run_shields(
        snap: &Snapshot,
        view: Result<MountView, String>,
    ) -> Result<(DiscoveryReport, Vec<Shield>), String> {
        let guard = prepare(snap, view)?;
        Ok((discover(&guard), guard.shields().to_vec()))
    }

    #[test]
    fn an_alias_under_an_excluded_directory_protects_the_source_from_the_other_side() -> TestResult
    {
        let l = layout()?;
        let snap = snapshot(&[&l.projects], &[&l.guard])?;
        // 对照：没有绑定入口时两个项目都是候选。
        let (control, _) = run_shields(&snap, view(&l.base, ""))?;
        assert_eq!(control.candidates.len(), 2, "{:?}", control.issues);

        let line = bind(&l.base, 7, &l.proj, &l.guard.join("alias"));
        let (report, shields) = run_shields(&snap, view(&l.base, &line))?;
        assert_eq!(report.candidates.len(), 1, "{:?}", report.issues);
        assert!(
            report.candidates[0]
                .path
                .starts_with(l.projects.join("proj2"))
        );
        assert_eq!(pruned_paths(&report), [l.proj.as_path()]);
        let why = &report
            .issues
            .iter()
            .find(|i| i.path == l.proj)
            .ok_or("缺少剪枝事项")?
            .reason;
        assert!(
            why.contains("经绑定挂载的另一入口") && why.contains("位于全局排除路径下"),
            "{why}"
        );
        assert_eq!(shields.len(), 1);
        assert_eq!(shields[0].path, l.proj);
        assert!(
            matches!(&shields[0].verdict, Verdict::Excluded(why) if why.contains("位于全局排除路径下")),
            "{shields:?}"
        );
        Ok(())
    }

    #[test]
    fn a_marker_in_a_configured_root_protects_through_the_alias_in_both_root_orders() -> TestResult
    {
        for reversed in [false, true] {
            let l = layout()?;
            fs::write(l.guard.join(".noclean"), b"")?;
            let roots: Vec<&Path> = if reversed {
                vec![&l.guard, &l.projects]
            } else {
                vec![&l.projects, &l.guard]
            };
            let snap = snapshot(&roots, &[])?;
            let line = bind(&l.base, 7, &l.proj, &l.guard.join("alias"));
            let (report, shields) = run_shields(&snap, view(&l.base, &line))?;
            assert_eq!(
                report.candidates.len(),
                1,
                "reversed={reversed}: {:?}",
                report.issues
            );
            assert!(
                report.candidates[0]
                    .path
                    .starts_with(l.projects.join("proj2"))
            );
            assert!(
                matches!(&shields[0].verdict, Verdict::Marker(_)),
                "{shields:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn a_marker_outside_every_configured_root_does_not_widen_the_search() -> TestResult {
        let l = layout()?;
        fs::write(l.guard.join(".noclean"), b"")?;
        // guard 既不是扫描根也未被排除：标记不向配置范围之外查找，两个项目照常。
        let snap = snapshot(&[&l.projects], &[])?;
        let line = bind(&l.base, 7, &l.proj, &l.guard.join("alias"));
        let (report, shields) = run_shields(&snap, view(&l.base, &line))?;
        assert_eq!(report.candidates.len(), 2, "{:?}", report.issues);
        assert!(shields.is_empty());
        Ok(())
    }

    #[test]
    fn a_protected_source_inside_a_candidate_is_an_excluded_branch_and_a_candidate_inside_is_pruned()
    -> TestResult {
        let l = layout()?;
        let extra = l.proj.join("target/debug/incremental");
        fs::create_dir_all(&extra)?;
        let snap = snapshot(&[&l.projects], &[&l.guard])?;
        let line = bind(&l.base, 7, &extra, &l.guard.join("alias"));
        let guard = prepare(&snap, view(&l.base, &line))?;
        let report = discover(&guard);
        // 候选 proj/target 保留，其内部的受保护分支按排除路径处理（评估时保留子树）。
        assert!(
            report
                .candidates
                .iter()
                .any(|c| c.path == l.proj.join("target")),
            "{:?}",
            report.issues
        );
        assert_eq!(
            guard.protection(&extra)?.map(|hit| hit.cause),
            Some(Cause::Excluded)
        );
        assert_eq!(
            guard.protection(&extra.join("deep/file"))?.map(|h| h.cause),
            Some(Cause::Excluded)
        );
        assert!(
            guard
                .protection(&l.proj.join("target/debug/deps"))?
                .is_none()
        );

        // 受保护的来源就是候选本身：不列为候选。
        let target = l.proj.join("target");
        let line = bind(&l.base, 7, &target, &l.guard.join("alias"));
        let (report, _) = run_shields(&snap, view(&l.base, &line))?;
        assert!(
            report
                .candidates
                .iter()
                .all(|c| !c.path.starts_with(&l.proj)),
            "{:?}",
            report.candidates
        );
        assert!(
            pruned_paths(&report).contains(&target.as_path()),
            "{:?}",
            report.issues
        );
        Ok(())
    }

    #[test]
    fn several_entries_for_one_source_yield_one_protected_path() -> TestResult {
        let l = layout()?;
        let other = l.base.join("open");
        fs::create_dir_all(&other)?;
        let snap = snapshot(&[&l.projects], &[&l.guard])?;
        let extra = format!(
            "{}{}{}",
            bind(&l.base, 7, &l.proj, &l.guard.join("a1")),
            bind(&l.base, 8, &l.proj, &l.guard.join("a2")),
            bind(&l.base, 9, &l.proj, &other.join("unprotected")),
        );
        let (report, shields) = run_shields(&snap, view(&l.base, &extra))?;
        assert_eq!(shields.len(), 1, "{shields:?}");
        assert_eq!(report.candidates.len(), 1, "{:?}", report.issues);
        Ok(())
    }

    #[test]
    fn an_entry_whose_protection_cannot_be_established_is_unverified_and_stays_local() -> TestResult
    {
        let l = layout()?;
        // 入口位于不存在的目录之下：mountinfo 与实际不符，无法判断它是否受保护。
        let ghost = l.base.join("ghost/alias");
        let snap = snapshot(&[&l.projects], &[&l.guard])?;
        let guard = prepare(&snap, view(&l.base, &bind(&l.base, 7, &l.proj, &ghost)))?;
        let report = discover(&guard);
        assert!(
            matches!(guard.shields()[0].verdict, Verdict::Unverified(_)),
            "{:?}",
            guard.shields()
        );
        // 受影响的 proj 是局部故障，不得当作无冲突；无关的兄弟项目不受影响。
        let failed: Vec<_> = report
            .issues
            .iter()
            .filter(|i| i.kind == IssueKind::Error)
            .map(|i| i.path.as_path())
            .collect();
        assert_eq!(failed, [l.proj.as_path()], "{:?}", report.issues);
        assert_eq!(report.candidates.len(), 1);
        assert!(
            report.candidates[0]
                .path
                .starts_with(l.projects.join("proj2"))
        );
        assert!(guard.protection(&l.proj).is_err());
        Ok(())
    }

    #[test]
    fn a_shadowed_entry_creates_no_protection_and_other_devices_are_unrelated() -> TestResult {
        let l = layout()?;
        let snap = snapshot(&[&l.projects], &[&l.guard])?;
        // 之后在 guard 上叠了 tmpfs：guard/alias 不可见，来源只经原路径可达，没有可证明的受保护入口。
        let extra = format!(
            "{}8 {} 0:70 / {} rw - tmpfs t rw\n",
            bind(&l.base, 7, &l.proj, &l.guard.join("alias")),
            platform::mount_id(&l.base)?,
            l.guard.display()
        );
        let (report, shields) = run_shields(&snap, view(&l.base, &extra))?;
        assert!(shields.is_empty(), "{shields:?}");
        assert_eq!(report.candidates.len(), 2, "{:?}", report.issues);

        // 另一设备号的挂载与来源无关。
        let extra = format!(
            "7 {} 0:80 {} {} rw - tmpfs t rw\n",
            platform::mount_id(&l.base)?,
            l.proj.display(),
            l.guard.join("alias").display()
        );
        let (report, shields) = run_shields(&snap, view(&l.base, &extra))?;
        assert!(shields.is_empty());
        assert_eq!(report.candidates.len(), 2);
        Ok(())
    }

    // ---- 保护证据的合并（L-17）---------------------------------------------

    fn samples() -> Vec<Verdict> {
        vec![
            Verdict::Excluded("a".into()),
            Verdict::Excluded("b".into()),
            Verdict::Unverified("x".into()),
            Verdict::Unverified("y".into()),
            Verdict::Marker("m".into()),
            Verdict::Marker("n".into()),
        ]
    }

    #[test]
    fn merging_is_commutative_associative_idempotent_and_monotone() {
        let all = samples();
        for a in &all {
            assert_eq!(a.clone().merge(a.clone()), *a, "幂等");
            for b in &all {
                let ab = a.clone().merge(b.clone());
                assert_eq!(ab, b.clone().merge(a.clone()), "交换律");
                assert!(ab >= *a && ab >= *b, "单调：合并不会降低任何一方的强度");
                for c in &all {
                    assert_eq!(
                        ab.clone().merge(c.clone()),
                        a.clone().merge(b.clone().merge(c.clone())),
                        "结合律"
                    );
                }
            }
        }
        // 任意多份证据的合并与顺序、分组无关。
        let forward = Verdict::merge_all(all.clone());
        let backward = Verdict::merge_all(all.iter().rev().cloned());
        assert_eq!(forward, backward);
        assert_eq!(forward, Some(Verdict::Marker("n".into())));
        assert_eq!(Verdict::merge_all(Vec::new()), None);
    }

    #[test]
    fn marker_outranks_unverified_and_unverified_outranks_exclusion_without_losing_fault_semantics()
    {
        let excluded = Verdict::Excluded("e".into());
        let unverified = Verdict::Unverified("u".into());
        let marker = Verdict::Marker("m".into());
        assert_eq!(excluded.clone().merge(unverified.clone()), unverified);
        assert_eq!(unverified.clone().merge(marker.clone()), marker);
        // 无法核验保留故障语义：得到错误原因而不是命中；其他两类是已确认的命中。
        assert_eq!(unverified.clone().into_result(), Err("u".to_string()));
        assert_eq!(
            excluded.merge(unverified).into_result(),
            Err("u".to_string()),
            "局部的排除不代表其余范围可以放行"
        );
        assert_eq!(
            marker.clone().into_result().map(|hit| hit.cause),
            Ok(Cause::Marker)
        );
    }

    #[test]
    fn derived_evidence_for_one_range_is_merged_independent_of_every_order() -> TestResult {
        // 同一来源经两个入口：excluded 目录下的 a 与带标记的扫描根下的 z。入口名称、挂载记录顺序、根顺序全部互换。
        let mut seen = Vec::new();
        for (x, m) in [("a", "z"), ("z", "a")] {
            for swap_lines in [false, true] {
                for reversed_roots in [false, true] {
                    let l = layout()?;
                    let excluded = l.base.join(x);
                    let marked = l.base.join(m);
                    fs::create_dir_all(excluded.join("alias"))?;
                    fs::create_dir_all(marked.join("alias"))?;
                    fs::write(marked.join(".noclean"), b"")?;
                    let mut lines = [
                        bind(&l.base, 7, &l.proj, &excluded.join("alias")),
                        bind(&l.base, 8, &l.proj, &marked.join("alias")),
                    ];
                    if swap_lines {
                        lines.reverse();
                    }
                    let mut roots: Vec<&Path> = vec![&l.projects, &marked];
                    if reversed_roots {
                        roots.reverse();
                    }
                    let snap = snapshot(&roots, &[&excluded])?;
                    let (report, shields) = run_shields(&snap, view(&l.base, &lines.concat()))?;
                    // 整候选免于清理：proj 不是候选，兄弟项目照常。
                    assert_eq!(report.candidates.len(), 1, "{:?}", report.issues);
                    assert_eq!(shields.len(), 1);
                    let Verdict::Marker(why) = &shields[0].verdict else {
                        return Err(format!("应为豁免标记: {shields:?}").into());
                    };
                    seen.push(why.replace(&l.base.display().to_string(), "<base>"));
                }
            }
        }
        seen.sort();
        seen.dedup();
        assert_eq!(
            seen.len(),
            2,
            "说明文字只随入口名称而变，类别不变: {seen:?}"
        );
        Ok(())
    }

    #[test]
    fn explicit_exclusion_and_derived_protections_are_merged_not_short_circuited() -> TestResult {
        let l = layout()?;
        let marked = l.base.join("marked");
        fs::create_dir_all(marked.join("alias"))?;
        fs::write(marked.join(".noclean"), b"")?;
        // proj 同时是显式排除路径，也经带标记的入口被保护：标记不被显式排除的提前返回降级。
        let snap = snapshot(&[&l.projects, &marked], &[&l.proj])?;
        let line = bind(&l.base, 7, &l.proj, &marked.join("alias"));
        let guard = prepare(&snap, view(&l.base, &line))?;
        let hit = guard.protection(&l.proj.join("target"))?.ok_or("应命中")?;
        assert_eq!(hit.cause, Cause::Marker, "{hit:?}");
        // 只有显式排除时仍是排除。
        let snap = snapshot(&[&l.projects], &[&l.proj])?;
        let guard = prepare(&snap, view(&l.base, ""))?;
        let hit = guard.protection(&l.proj.join("target"))?.ok_or("应命中")?;
        assert_eq!(hit.cause, Cause::Excluded);
        Ok(())
    }

    #[test]
    fn nested_protection_ranges_are_merged_by_covering_and_by_interior() -> TestResult {
        let l = layout()?;
        let (outer, inner) = (
            l.proj.join("target/cache"),
            l.proj.join("target/cache/deep"),
        );
        let snap = snapshot(&[&l.projects], &[])?;
        let shield = |path: &Path, verdict: Verdict| Shield {
            path: path.to_path_buf(),
            verdict,
        };
        let guard = Guard::with_shields(
            &snap,
            vec![
                shield(&outer, Verdict::Excluded("outer".into())),
                shield(&inner, Verdict::Marker("inner".into())),
            ],
        );
        // 覆盖：内层路径同时被两个范围覆盖，取较强者；外层只被排除覆盖。
        assert_eq!(
            guard.protection(&inner)?.map(|h| h.cause),
            Some(Cause::Marker)
        );
        assert_eq!(
            guard.protection(&outer)?.map(|h| h.cause),
            Some(Cause::Excluded)
        );
        // 候选内部：外层排除之内存在更强的标记，整个候选免于清理，而不是只保留外层。
        assert_eq!(
            guard.protection_within_candidate(&outer)?.map(|h| h.cause),
            Some(Cause::Marker)
        );
        // 内部有无法核验的范围：不得因为外层已确认排除就当作可以选择性清理。
        let guard = Guard::with_shields(
            &snap,
            vec![
                shield(&outer, Verdict::Excluded("outer".into())),
                shield(&inner, Verdict::Unverified("inner unknown".into())),
            ],
        );
        assert!(guard.protection_within_candidate(&outer).is_err());
        assert!(guard.protection(&outer).is_ok(), "外层自身仍是已确认的排除");
        assert!(guard.protection(&inner).is_err(), "无法核验保留故障语义");
        // 确认的标记与无法核验并存：已确认整候选免于清理，不需要核验其余证据。
        let guard = Guard::with_shields(
            &snap,
            vec![
                shield(&outer, Verdict::Excluded("outer".into())),
                shield(
                    &inner,
                    Verdict::Unverified("inner unknown".into())
                        .merge(Verdict::Marker("confirmed".into())),
                ),
            ],
        );
        assert_eq!(
            guard.protection(&inner)?.map(|h| h.cause),
            Some(Cause::Marker)
        );
        Ok(())
    }

    #[test]
    fn an_early_prune_does_not_downgrade_a_stronger_lexical_protection_of_the_entry() -> TestResult
    {
        let l = layout()?;
        let point = l.guard.join("alias");
        let snap = snapshot(&[&l.projects], &[&l.guard])?;
        // 入口位于排除目录之下（外层先命中排除），其覆盖范围同时被带标记的传递范围词法覆盖。
        let guard = Guard::with_shields(&snap, Vec::new());
        assert!(matches!(
            guard.gate(&point),
            Gate::Pruned(hit) if hit.cause == Cause::Excluded
        ));
        let guard = Guard::with_shields(
            &snap,
            vec![Shield {
                path: point.clone(),
                verdict: Verdict::Marker("m".into()),
            }],
        );
        assert!(matches!(
            guard.gate(&point),
            Gate::Pruned(hit) if hit.cause == Cause::Marker
        ));
        Ok(())
    }

    // ---- 单轮生命周期与准备失败（A-01）---------------------------------------

    #[test]
    fn two_rounds_with_different_configurations_share_no_observations() -> TestResult {
        let l = layout()?;
        // 第一轮排除 proj（身份与词法都记入保护依据）。
        let first = snapshot(&[&l.projects], &[&l.proj])?;
        let guard = prepare(&first, view(&l.base, ""))?;
        assert!(guard.protection(&l.proj)?.is_some());
        assert_eq!(discover(&guard).candidates.len(), 1);
        drop(guard);
        // 第二轮的配置没有排除：保护依据重新准备，不沿用上一轮的任何结论。
        let second = snapshot(&[&l.projects], &[])?;
        let guard = prepare(&second, view(&l.base, ""))?;
        assert!(guard.protection(&l.proj)?.is_none());
        assert_eq!(discover(&guard).candidates.len(), 2);
        Ok(())
    }

    #[test]
    fn without_a_mount_snapshot_there_is_no_guard_to_scan_with() -> TestResult {
        // 没有挂载快照时不存在 `Guard`：准入后的 `Admitted` 不提供任何保护判断，空的保护集合不会被误当作“确认没有保护”。
        let l = layout()?;
        let snap = snapshot(&[&l.projects], &[])?;
        let err = prepare(&snap, Err("无快照".into())).err().ok_or("应失败")?;
        assert_eq!(err, "无快照");
        Ok(())
    }

    #[test]
    fn an_unreadable_exclusion_boundary_is_refused_at_admission() -> TestResult {
        use std::os::unix::fs::PermissionsExt;
        let l = layout()?;
        let sealed = l.base.join("sealed");
        fs::create_dir_all(sealed.join("inner"))?;
        fs::set_permissions(&sealed, fs::Permissions::from_mode(0o000))?;
        // 权限屏障对 root 无效：以 root 运行时无法制造该故障，必须失败而不是静默通过。
        let running_as_root = fs::read_to_string("/proc/self/status")?
            .lines()
            .any(|line| line.starts_with("Uid:") && line.split_whitespace().nth(2) == Some("0"));
        let snap = snapshot(&[&l.projects], &[&sealed.join("inner")])?;
        let outcome = Admitted::admit(&snap);
        fs::set_permissions(&sealed, fs::Permissions::from_mode(0o755))?;
        assert!(!running_as_root, "该用例依赖权限屏障，须以非 root 用户运行");
        assert!(
            matches!(outcome, Err(AdmitError::Boundary(_))),
            "无法读取排除路径的身份时不得在不完整的排除下继续"
        );
        Ok(())
    }
}
