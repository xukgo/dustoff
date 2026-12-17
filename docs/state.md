# 当前设计与验证状态

## 当前身份与授权

截至 2026-12-17，当前产品源码基线为 `0c687dc`，V1 的 P0–P6 均已完成。维护者授权范围及仍有效的限制见根 [AGENTS.md](../AGENTS.md)。本库当前没有未完成的产品实施任务。

## 活动任务

当前无活动产品实施任务；已完成计划由 Git 历史追溯。

## 验证状态

P0–P6 的当前实测结果、测试映射、资格结论与未覆盖项统一见[测试追踪](testing/traceability.md)。测试结果仅适用于其中记录的平台、工具链和沙箱条件。

## 当前已知限制

| 范围 | 当前限制 | 详细证据 |
| --- | --- | --- |
| Windows | 目录同步仍为空实现；未知重解析点标签和交互式控制台 Ctrl+C 尚无端到端/交互会话验证 | [测试追踪：覆盖缺口](testing/traceability.md#缺口清单)、[信号与日志工程边界](engineering/build-and-release.md#信号运行日志与错误处理) |
| Linux 挂载 | btrfs 实机及真实 `/proc/self/mountinfo` 不可读端到端场景未验证 | [测试追踪：覆盖缺口](testing/traceability.md#缺口清单) |
| 文件故障与持久性 | Windows 原生系统调用 `EIO` 注入及断电持久性未验证 | [测试追踪：覆盖缺口](testing/traceability.md#缺口清单) |
| 构建锁 | 已验证 Cargo 默认布局；独立构建目录、无锁布局及探测后启动的新构建不在保证范围内 | [测试追踪：覆盖缺口](testing/traceability.md#缺口清单)、[活跃构建锁契约](design/cleanup-safety.md#活跃构建锁) |
| 运行日志资源 | 清单记录集合与写回缓冲驻留内存；异常超长字符串仍可能消耗较多资源 | [运行日志契约](design/observability.md#运行日志归属与轮转) |

## Design Blocker

当前无活跃 Design Blocker。现行产品契约从[设计入口](design/index.md)查阅；历史取舍从[ADR 索引](adr/index.md)查阅。

## 待验证依赖假设

kondo-lib 的适配范围、附加访问与错误可见性仍须按锁定版本逐类核验；Cargo 构建锁的保证限于已验证的默认布局。资格证据与边界见[测试追踪](testing/traceability.md#依赖资格现状)、[发现依赖](engineering/build-and-release.md#项目发现依赖)及[活跃构建锁契约](design/cleanup-safety.md#活跃构建锁)。源码核查不等于完整平台验证。
