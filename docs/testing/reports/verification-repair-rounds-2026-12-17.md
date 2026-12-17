# 复审修复验收记录（2026-12-17）

> **文档定位**：按原文保留第二至第六轮复审修复验收表，属于追加型验证历史。当前验收规格见 [设计验收入口](../../design/verification/index.md)，当前测试状态见 [测试追踪](../traceability.md)。本报告不定义现行产品契约，也不替代当前覆盖缺口。

## 第二轮复审修复验收

### 修复验收表

| 编号 | 场景 | 期望 | 验证 |
| --- | --- | --- | --- |
| L-01 | 合法版本 2 清单登记的身份与用户新建同名文件相同，文件无归属头 | 不接管、不追加、不轮转、不清退，清单与文件字节不变，降级并报告 | `review_round2` 的 `l01_reused_identity_of_a_user_active_file_is_not_adopted` |
| L-01 | 身份相同但归属头缺失、截断、损坏、未知版本、令牌不符（小文件与大于单文件上限的大文件） | 同上 | `run_log_ownership` 的 `l01_same_identity_but_foreign_or_damaged_header_is_never_adopted` |
| L-01 | 同名替换且 inode 不同；归属头有效但身份不符（`dev`、`ino` 各一）；归属头有效但硬链接数为 2 | 不认领、不追加，所有文件字节不变 | `l01_replacement_*`、`l01_valid_header_with_a_different_identity_*`、`l01_valid_header_with_an_extra_hard_link_*` |
| L-01 | pending 恢复时目标归属头令牌与意图不符；封存文件令牌与清单不符且保留数量被调低 | 不移除活动名称、不提交、意图保持；不删除封存文件，仅移除登记 | `l01_pending_recovery_*`、`l01_sealed_file_*` |
| L-01 | 版本 1 清单与旧日志 | 原样保留，诊断含版本、不自动迁移与人工处理建议，预演继续 | `l01_version_one_manifest_and_old_logs_are_kept_untouched` |
| L-01 | 创建中断：仅有令牌且无文件；文件头相符；文件为空；头令牌属于他人 | 新令牌重建；补登记并继续；降级；降级 | `l01_interrupted_creation_recovers_only_with_a_matching_header` |
| L-01 | 正常创建、追加、重启、轮转、清退；两个目录令牌不同；随机源失败；归属头计入单文件上限 | 令牌与归属头相符且独立；失败时不创建任何文件也无默认令牌；任何日志文件不超过上限 | `l01_normal_lifecycle_*`、`l01_two_fresh_directories_*`；`runlog` 单元 `random_source_failure_*`、`size_limit_counts_the_ownership_header` |
| L-02 | 历史路径经父目录别名与活动日志、缺失活动名、未来轮转编号、运行文件名、清单、临时文件或锁重合 | 退出码 1，拒绝于任何锁或日志文件创建之前，目录内容与活动日志字节不变 | `review_round2` 的 `l02_*`，`review_regressions` 的两个 `r01_*` 用例 |
| L-02 | 独立历史路径 | 正常通过，预演不写历史 | `l02_legal_independent_history_path_is_accepted_as_control` |
| L-03 | 扫描根经别名到达被排除目录，或别名排除指向根的祖先 | 不产生可清理候选；链接祖先给出局部故障；别名排除命中祖先 | `l03_alias_root_*`，`l03_exclusion_reached_*` |
| L-03 | 外层根标记在两种根顺序下保护别名子项目；排除按路径分量比较且覆盖任意深度 | 结论与根顺序无关 | `l03_marker_*`，`l03_control_*` |
| L-03 | 位置无法核实的别名根与一个独立根并存；不存在的根与一个独立根并存 | 前者使全部候选保守停止并说明原因；后者不影响其他根 | `l03_unverifiable_alias_root_*`，`l03_missing_root_*` |
| L-03 | 链接祖先的目标目录、被排除祖先之下的子目录、外层根标记之下的子目录均设为 mode 000 | 报告链接 / 排除 / 标记原因，输出中没有 `Permission denied`，证明未访问屏障之后的路径；须以非 root 运行 | `l03_link_ancestor_*`，`l03_excluded_ancestor_*`，`l03_outer_root_marker_*` |
| L-04 | 排除子树内部为符号链接、普通文件或不可读 | 结论一致，排除子树内部不被访问 | `l04_excluded_*` |
| L-04 | 有效输出目录与被排除且不可读的分支并存（分支名排在有效证据前后两种顺序） | 不进入受保护分支，不是证据故障，候选成立 | `l04_valid_evidence_coexists_*`；`license` 单元 `valid_evidence_coexists_*` |
| L-04 | 有效输出目录与符号链接输出目录、权限错误、守卫故障并存（名称前后两种顺序） | 全部输出目录都核验，有效证据不掩盖故障，候选失败 | `l04_valid_evidence_never_masks_*`；`license` 单元 `valid_evidence_never_masks_*`、`guard_fault_is_unsafe_*` |
| Windows | 候选内部 Junction；候选本身为 Junction；经 Junction 发现项目；哨兵含标记、锁与大文件 | 保留入口与必要祖先，不计量，不读取目标；候选本身为 Junction 时无候选；不经 Junction 发现项目；哨兵不变 | `tests/windows_reparse.rs`（仅 Windows，本机未运行） |
| Windows | 无法识别的重解析点（不带 name‑surrogate 位） | 不按普通目录或文件放行，评估时停止整个候选 | `platform` 单元 `only_reparse_points_not_reported_as_links_are_unrecognized`（判定表）；端到端未验证 |

## 第三轮复审修复验收

### 第三轮修复验收表

| 编号 | 场景 | 期望 | 验证 |
| --- | --- | --- | --- |
| L-08 | 历史文件是日志目录外的符号链接，指向已登记的轮转文件，并调低保留数 | 退出码 1，拒绝于任何锁与日志副作用之前；`.1`、链接、清单、日志目录字节全部不变，重启后同样 | `run_log_ownership` 的 `l08_history_leaf_link_*` |
| L-08 | 多级末端链接链；多级父目录别名指向已登记、未来编号、活动日志；指向未登记同名文件 | 同上 | `l08_link_chains_*`、`l08_link_to_an_unregistered_*` |
| L-08 | 历史链接指向日志目录外的普通文件 | 正常通过，预演不写历史，按保留数清退 | `l08_independent_history_link_*` |
| L-08 | 配置文件为末端链接指向运行日志；Windows 名称大小写 | 冲突；折叠后相同，拒绝预演且不改写冲突文件 | `config` 单元 `config_leaf_link_*`、`windows_names_*` |
| L-08 | 持锁后已登记的封存文件与保留的历史链接是同一对象 | 整体降级，不清退，历史链接不悬空 | `runlog` 单元 `registered_objects_sharing_*` |
| L-09 A | 候选就是经绑定挂载到达的独立扫描根（两种根顺序） | 不作为候选，0 B | `bind_mount_roots` 的 `candidate_that_is_an_independent_root_*` |
| L-09 B | 父候选内部目录是经绑定挂载到达的独立根（两种根顺序） | 保留该子树，选择性清理，不计量受保护文件 | `independent_root_inside_a_candidate_*` |
| L-09 | 被排除对象经绑定挂载到达；普通单根；指向不同对象的两个入口；独立设备挂载作为根 | 仍被排除；候选 1；两个候选都保留；独立挂载保留扫描能力（两种根顺序） | 同文件其余用例 |
| L-09 C | 绑定挂载来源的祖先带豁免标记，扫描根 `[real, alias]` 与 `[alias, real]`（独立脚本 marked） | 别名入口经挂载信息推出来源位于外层配置根的标记之下，被剪枝，候选 0，0 B；两种顺序一致 | `bind_mount_roots` 的 `marker_above_the_bind_source_*` |
| L-09 C | 排除来源的父目录，仅扫描别名（独立脚本 excluded_parent） | 别名被剪枝，候选 0 | `exclusion_of_the_bind_source_parent_*` |
| L-09 C | 仅扫描别名，标记位于全部配置根与排除之外 | 维持既有设计：不向配置范围之外查找标记，候选 1，6 B | `alias_only_scan_with_the_marker_outside_*` |
| L-09 C | 挂载根不等于扫描根：扫描根位于绑定挂载内的多级子目录（标记与排除两种保护） | 同样受保护 | `scan_root_in_a_multi_level_subdirectory_*` |
| L-09 C | 同一目录有多个绑定入口，经不同入口排除（扫描 alias 排除 alias2；扫描 alias2 排除来源；扫描 alias 排除来源的父目录） | 均被剪枝，不因入口不同而绕过 | `exclusion_is_found_through_any_of_several_bind_entries` |
| L-09 C | 来源目录名含非 UTF-8 字节，别名目录名含空格（mountinfo 八进制转义） | 受保护，候选 0；去掉标记的对照为可清理 | `spaces_escapes_and_non_utf8_bytes_*` |
| L-09 C | 来源被后挂载的 tmpfs 遮盖 | 没有可见别名，不产生幻影别名；目录只经别名可达，按能力边界仍可清理 | `a_mount_shadowing_the_source_*` |
| L-09 C | 系统调用轨迹：标记与排除两种保护验证别名时 | `mountinfo` 只读一次；受保护目录之下除标记查询外无访问；别名入口之下除标记查询外无访问 | `verifying_aliases_never_enters_the_protected_subtree` |
| L-09 C | mountinfo 解析：分量边界不是字符串前缀、八进制转义、空格、非 UTF-8、btrfs 式挂载根 `/@home`、嵌套与重复入口、独立设备、叠加遮蔽、歧义、实际观察不一致、损坏输入（八类） | 解析与别名推导正确；歧义、不一致、损坏一律报错，不得得出“无别名” | `mounts` 单元 12 个（合成输入，不是真实平台验证）；其中一个读取本进程真实 mountinfo 并核对根挂载 ID |
| L-09 C | mountinfo 不可读或损坏 | 整体失败（退出码 1，第四轮 L-15 取代原先的 2）：本轮未执行扫描，不输出候选报告；见[第四轮验收表](#第四轮修复验收表) | `runner` 单元 `an_unreadable_snapshot_*`、`an_unparseable_snapshot_*`（进程内合成快照；**真实命名空间中覆盖 `/proc/self/mountinfo` 的端到端用例未执行**） |
| L-09 C | 快照与实际观察不一致（扫描根挂载 ID、别名为不同目录、别名不存在） | 仅该根为局部故障，不遍历；其他根继续；不得当作无冲突 | `discovery` 单元 `an_unmappable_scan_root_*`、`an_alias_that_*` |
| L-09 C | 别名入口被排除且不存在 | 剪枝并说明经绑定挂载的另一入口受保护，不核验其内部 | `discovery` 单元 `a_protected_alias_prunes_*` |
| L-09 C | 独立设备挂载（tmpfs）与普通单根的正向对照 | 保留既有扫描能力与候选 | `separate_device_mount_scanned_as_a_root_*`、`ordinary_single_root_control_*`、`a_live_mountinfo_of_this_process_*` |
| L-10 | 活动日志被原地截断、同长度改为他人令牌、归属头被同长度内容覆盖 | 不追加，文件字节不变，粘性故障；恢复原内容后本进程仍不写入；新进程重新核验后恢复 | `runlog` 单元 `append_stops_when_the_held_object_*`、`append_verification_is_made_*` |
| L-11 | 外层默认或自定义标记与单列深层根（两种根顺序）；被排除祖先；链接祖先；不存在的根；合法独立根 | 系统调用轨迹中外层保护未通过时没有任何对其下子路径的访问；合法独立根被遍历（对照） | `access_trace` 全部用例 |
| L-11 | 目录可列出但不可搜索，读取子项元数据失败 | 局部故障（退出码 2），不是“位于全局排除路径下” | `review_round2` 的 `exclusion_identity_read_failure_*` |
| L-12 | pending 双链接现场：长度变化；等长但修改时间变化；链接数为 3；重复重启 | 不移除活动名称，不提交封存记录，pending 保留，所有文件字节不变，降级并说明原因 | `run_log_ownership` 的 `l12_*` |
| L-12 | 双链接正常恢复；已移除活动名称的正常恢复；目标为他人对象 | 完成恢复；完成恢复；清除意图且不触碰目标 | 既有 `r01_interrupted_*` |

## 第四轮复审修复验收

### 第四轮修复验收表

| 编号 | 场景 | 期望 | 验证 |
| --- | --- | --- | --- |
| L-13 | 运行期间原清单被改名保存、原位写入另一普通文件（独立脚本 live，端到端），随后轮转 | 退出 0 且告警；他人的文件字节不变，原清单未被触碰，没有产生轮转，无残留临时文件 | `run_log_ownership` 的 `l13_manifest_replaced_while_running_*`；`runlog` 单元 `rotation_does_not_overwrite_a_manifest_replaced_while_running`（含重启后降级且不改动他人文件） |
| L-13 | 清单被移走；被原地截断或改写 | 不在原位重建；不覆盖被改写的内容；粘性故障 | `l13_manifest_moved_away_or_rewritten_*`；`runlog` 单元 `rotation_does_not_recreate_*`、`rotation_does_not_overwrite_a_manifest_rewritten_in_place` |
| L-13 | 清单变为多硬链接对象、目录、符号链接；同一对象原地截断、同长度改写并改变修改时间 | 拒绝替换，不跟随，不覆盖 | `manifest` 单元 `a_manifest_replaced_by_*`、`in_place_truncation_*`；`runlog` 单元 `rotation_does_not_replace_a_manifest_that_became_*` |
| L-13 | 首次创建前目标被抢先创建；核验之后、发布之前被抢先创建 | 不覆盖后来出现的文件；Linux 硬链接或 Windows 禁止覆盖重命名失败，临时文件仍属本次且可移除时被清理 | `manifest` 单元 `first_publication_never_overwrites_*`、`first_publication_is_atomic_*` |
| L-13 | 临时文件在发布前被替换；在失败清理前被替换；留有不属于本次的临时文件 | 不发布、不删除他人对象，原样保留并说明；仍属本次的失败清理会删除 | `manifest` 单元 `a_temporary_file_replaced_before_publishing_*`、`a_failed_publication_removes_only_its_own_temporary_file`、`a_leftover_temporary_file_*`（测试接缝 `store_with`） |
| L-13 | Windows 超过 260 个 UTF-16 码元的 Unicode 清单路径，首次发布后立即替换 | 首次发布保留临时对象身份，单链接，临时名消失。后续替换可读回一致证据 | `manifest` 单元 `first_publication_preserves_identity_on_long_windows_paths` |
| L-13 | Windows 最后核验后持有禁止删除共享的临时文件句柄 | 首次发布失败，目标仍缺失。清理失败须报告并保留原临时对象，不重试 | `manifest` 单元 `first_publication_stops_on_windows_sharing_conflict` |
| L-13 | 无外部干预：连续多次发布、连续轮转与清退；端到端同场景 | 每次发布以上一次的对象证据为预期并更新；正常轮转，清单登记 | `manifest` 单元 `first_publication_and_consecutive_publications_*`；`runlog` 单元 `normal_rotation_and_retention_*`；`l13_without_interference_*` |
| L-13 补充 | 轮转后实际写入的是新对象，该对象在首次追加前失去归属头 | 不追加；旧对象已正常封存 | `runlog` 单元 `the_object_appended_after_rotation_is_verified_*`（测试接缝 `append` 的观察点） |
| L-14 | 独立脚本 exclude、marked、marked-reverse、direct、control、deep、subdir，无兄弟与有兄弟两种布局 | 受保护项目不列为候选，不计入释放量；control 为正常候选；兄弟项目照常 | `bind_mount_roots` 的 `protection_is_the_same_from_either_side_*` |
| L-14 | 绑定来源是候选内部的目录：排除路径；豁免标记 | 排除路径：选择性清理 1 个，受保护内容不计量；豁免标记：整个候选免于清理（跳过 1 个，0 B） | `a_protected_source_inside_a_candidate_*` |
| L-14 | 一个来源三个入口（其中一个不受保护）；入口被 tmpfs 遮蔽；非 UTF-8 来源与带空格的挂载点；扫描根与挂载点不重合（两种挂载顺序）；不同深度的递归发现 | 任一受保护入口即保护；遮蔽后没有可证明的保护（能力边界）；转义正确；其余照常 | 同文件 `every_entry_of_one_source_*`、`a_shadowed_protected_entry_*`、`source_with_non_utf8_name_*`、`scan_root_and_mount_point_need_not_coincide_*`、`protection_holds_at_every_depth_*` |
| L-14 | 访问轨迹：来源内部放陷阱目录 | 受保护对象之内没有任何访问；单一扫描根时连来源目录自身也未读取；兄弟项目被读取（对照） | `verifying_protection_never_enters_the_protected_object_from_the_source_side`（`unshare -Urm` 内的权限屏障无效，故以轨迹而非权限错误证明） |
| L-14 | 合成快照：排除与豁免标记两种类别、标记在配置范围之外、无法确定入口是否受保护、多入口去重、遮蔽与不同设备 | 传递与剪枝正确；范围之外不扩大；无法确定仅影响覆盖范围，兄弟项目不受影响 | `shield` 单元 7 个；`mounts` 单元 `related_*` 4 个 |
| L-15 | 快照读取失败；快照解析失败 | 退出码 1；标准输出为空；标准错误为“本轮未执行扫描”及原因，不含“未发现候选”“局部故障” | `runner` 单元 `an_unreadable_snapshot_*`、`an_unparseable_snapshot_*`（进程内合成，经真实的编排、发现、评估与报告渲染） |
| L-15 | 多个根中仅一个无法对应快照；全部根正常但无候选；全部根按策略剪枝；经别名的已确认保护；整体失败与局部失败并存 | 2 且另一个根仍被报告；0；0；0；整体失败优先（1） | `one_unmappable_root_*`、`healthy_roots_without_candidates_*`、`a_confirmed_protection_through_an_alias_*`、`overall_failure_takes_priority_*`、`the_exit_code_follows_the_scope_*` |
| L-16 | 截断到文件系统类型的记录；缺少来源、超级块选项、文件系统类型；分隔符前字段不足、空字段 | 整份快照被拒绝 | `mounts` 单元 `truncated_and_incomplete_records_*`（12 种形态）、`corrupt_or_incomplete_input_*` |
| L-16 | 无可选字段、多个可选字段、未知合法可选字段、空来源、多余的尾部字段；非 UTF-8 与带转义路径；当前真实 Linux 快照 | 接受 | `complete_records_with_any_number_*`、`related_handles_escapes_*`、`the_real_mountinfo_of_this_process_*` |

## 第五轮复审修复验收

### 第五轮修复验收表

| 编号 | 场景 | 期望 | 验证 |
| --- | --- | --- | --- |
| L-17 | 同一目录（Cargo 产物内的 `target/cache`，9 B）同时经排除入口与带标记的配置根下的入口保护；独立脚本六个场景：marker、exclude、exclude-first、marker-first、exclude-first-reversed、marker-first-reversed | marker 与四个同时命中的场景：整候选跳过，0 B；exclude：选择性清理，6 B（受保护的 9 B 不计量）；结果与入口名称、挂载建立顺序、扫描根顺序无关，文件无副作用 | `bind_mount_roots` 的 `l17_script_scenarios_do_not_depend_on_entry_names_or_mount_order`（每项含两种根顺序） |
| L-17 | 受保护候选与无保护的兄弟项目并存；无保护对照 | 兄弟项目照常可清理；无保护时全部可清理 | `l17_unprotected_and_unrelated_candidates_*` |
| L-17 | 不同深度的保护范围重叠（排除入口保护 `target/cache`，标记入口保护其内部 `target/cache/deep`） | 整候选免于清理 | `l17_overlapping_protections_at_different_depths_*` |
| L-17 | 访问轨迹：两种保护同时命中，两种挂载顺序 | 受保护子树之内没有任何访问；兄弟项目被读取（对照） | `l17_the_protected_subtrees_are_never_entered_*` |
| L-17 | 合并性质：交换律、结合律、幂等、单调（有限枚举）；类别排序与无法核验的故障语义 | 结果与顺序、分组无关；无法核验得到错误而不是命中；强于排除、弱于豁免标记 | `shield` 单元 `merging_is_commutative_*`、`marker_outranks_unverified_*` |
| L-17 | 派生证据合并与全部顺序无关（入口名称、挂载记录顺序、根顺序各互换）；显式排除与派生标记同时命中；嵌套范围的覆盖与候选内部合并；入口核验在较弱保护处先停止时与入口自身的词法证据合并 | 均取较强者，不因提前返回降级；候选内部更强的证据使整个候选免于清理，无法核验使候选失败 | `shield` 单元 `derived_evidence_*`、`explicit_exclusion_and_derived_*`、`nested_protection_ranges_*`、`an_early_prune_*` |
| L-18 | 挂载快照整体失败，默认与 `--verbose`，日志正常与不可用；快照解析失败 | 终端恰好一条诊断（含原始原因与“本轮未执行扫描”）；标准输出为空；退出码 1；日志正常时日志中有且只有一条对应事件 | `runner` 单元 `an_unreadable_snapshot_*`、`an_unparseable_snapshot_*`（经与生产路径相同的订阅者构造函数 `runlog::subscriber`，终端写入端替换为内存缓冲） |
| L-18 | 正常无候选的正向对照；单根失败且存在其他正常候选 | 终端无诊断、日志无故障事件；局部故障退出码 2，每个事项日志一次、`--verbose` 终端一次，不含整体故障文字 | `runner` 单元 `healthy_scans_print_no_overall_failure_*` |
| A-01 | 两轮不同配置之间不复用观察结果；准备失败不放行；排除边界无法读取在准入阶段拒绝；没有挂载快照就没有 `Guard` | 第二轮不继承第一轮的排除结论；准入失败或快照缺失时不产生可用于发现的保护依据 | `shield` 单元 `two_rounds_with_different_configurations_*`、`an_unreadable_exclusion_boundary_*`、`without_a_mount_snapshot_*`（权限屏障用例须非 root） |
| A-01 | 重构前后行为保持 | 既有 304 项全部通过，期望不变；第三、四轮独立脚本观察值不变；原始访问轨迹约束保持 | 既有全部用例；见[测试追踪](../testing/traceability.md#对照场景与修复回归) |

## 第六轮复审修复验收

### 第六轮修复验收表

| 编号 | 场景 | 期望 | 验证 |
| --- | --- | --- | --- |
| L-19 | 没有挂载快照的平台（非 Linux），普通扫描根，没有 Junction 与别名（Linux 等价用例显式使用非零的实际观察值；不把卷序列号非零当作产品条件） | 扫描根正常进入；候选、类型与预计释放量正确；退出码 0；不出现“挂载信息不一致”；产物的目录项、文件内容、长度、修改时间与只读属性不变；不写入历史 | Windows 原生条件：`windows_reparse` 的 `an_ordinary_scan_root_is_entered_*`、`mounts` 的非 Linux 单元；Linux 上走同一条公共发现与评估路径的等价用例：`discovery` 单元 `a_platform_without_a_mount_snapshot_scans_*`；隔离副本对照（非 Linux 的 `MountView` 实现）见[测试追踪](../testing/traceability.md#对照场景与修复回归) |
| L-19 | Linux，没有别名，快照挂载 ID 与实际一致 | 正常扫描 | `discovery` 单元 `a_linux_root_without_aliases_*` 的一致分支；既有全部用例 |
| L-19 | Linux，没有别名，快照挂载 ID 与实际不一致 | 仅该根局部故障（退出码 2）、不遍历；另一个根保留结果 | `discovery` 单元 `a_linux_root_without_aliases_*`；`runner` 单元 `a_mount_id_mismatch_is_a_local_failure_even_when_there_are_no_aliases`；`mounts` 单元 `a_linux_snapshot_always_carries_a_mount_id_*` |
| L-19 | Linux，有别名且不一致；有效的受保护别名；快照不可得；快照损坏；单根映射失败 | 局部故障；按策略剪枝；整体失败（1）；整体失败（1）；局部故障（2）且另一个根独立 | 既有用例，期望不变：`an_unmappable_scan_root_*`、`a_protected_alias_prunes_*`、`runner` 的 `one_unmappable_root_*`、`an_unreadable_snapshot_*`、`an_unparseable_snapshot_*` |
| L-19 | “不适用”与“快照中的 ID 为 0”不得混同 | 不适用不比较；`Some(0)` 仍与实际观察比较 | `mounts` 单元 `a_platform_without_a_snapshot_is_not_applicable_*` |
