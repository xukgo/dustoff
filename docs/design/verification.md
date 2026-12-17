# 验收规格

> **Scope** 已确认验收预期的总入口与能力域导航。
> **Not Covered** 测试实现、平台实测结果及历史复审流水。
> **Source of Truth** 现行验收场景由本目录按能力域维护；测试入口、当前实测与缺口见 [测试追踪](../testing/traceability.md)。

## 能力域导航

| 能力域 | 验收规格 |
| --- | --- |
| 发现与授权 | [发现与授权验收](verification/discovery.md) |
| 清理安全 | [清理安全验收](verification/cleanup.md) |
| 历史与日志 | [历史与日志验收](verification/history.md) |
| 调度与重载 | [调度与重载验收](verification/runtime.md) |
| 命令与配置 | [命令与配置验收](verification/api.md) |
| 架构与平台 | [架构与平台验收](verification/architecture.md) |

## 兼容锚点

旧验收主题锚点保留如下，以维持仓内既有路由。

## 需求与验证层次

详见[需求与验证层次](verification/index.md#需求与验证层次).

## 项目发现与剪枝

详见[项目发现与剪枝](verification/discovery.md#项目发现与剪枝).

## 精确授权与构建锁

详见[精确授权与构建锁](verification/discovery.md#精确授权与构建锁).

## 并发变化与审计异常

详见[并发变化与审计异常](verification/cleanup.md#并发变化与审计异常).

## 删除授权

详见[删除授权](verification/cleanup.md#删除授权).

## 保护范围与目标匹配

详见[保护范围与目标匹配](verification/discovery.md#保护范围与目标匹配).

## 发现阶段的挂载边界

详见[发现阶段的挂载边界](verification/discovery.md#发现阶段的挂载边界).

## 跨轮扫描根授权

详见[跨轮扫描根授权](verification/discovery.md#跨轮扫描根授权).

## Windows 内部 Junction

详见[Windows 内部 Junction](verification/cleanup.md#windows-内部-junction).

## 挂载边界与选择性清理

详见[挂载边界与选择性清理](verification/cleanup.md#挂载边界与选择性清理).

## Windows 只读重试与硬链接

详见[Windows 只读重试与硬链接](verification/cleanup.md#windows-只读重试与硬链接).

## 硬链接与释放量

详见[硬链接与释放量](verification/cleanup.md#硬链接与释放量).

## 选择性清理与统计

详见[选择性清理与统计](verification/cleanup.md#选择性清理与统计).

## 删除结果未知

详见[删除结果未知](verification/cleanup.md#删除结果未知).

## 历史记录字段

详见[历史记录字段](verification/history.md#历史记录字段).

## 历史汇总口径

详见[历史汇总口径](verification/history.md#历史汇总口径).

## 自定义规则校验与顺序

详见[自定义规则校验与顺序](verification/discovery.md#自定义规则校验与顺序).

## 项目身份与内嵌仓库

详见[项目身份与内嵌仓库](verification/discovery.md#项目身份与内嵌仓库).

## daemon 首轮与轮间等待

详见[daemon 首轮与轮间等待](verification/runtime.md#daemon-首轮与轮间等待).

## 配置重载

详见[配置重载](verification/runtime.md#配置重载).

## 架构与生命周期

详见[架构与生命周期](verification/architecture.md#架构与生命周期).

## 平台与锁互操作

详见[平台与锁互操作](verification/architecture.md#平台与锁互操作).

## 路径解析与全局排除

详见[路径解析与全局排除](verification/discovery.md#路径解析与全局排除).

## 单次运行退出码

详见[单次运行退出码](verification/api.md#单次运行退出码).

## 配置入口与编解码

详见[配置入口与编解码](verification/api.md#配置入口与编解码).

## 审计路径可表示性

详见[审计路径可表示性](verification/cleanup.md#审计路径可表示性).

## 历史查询共享锁

详见[历史查询共享锁](verification/history.md#历史查询共享锁).

## 历史文件互斥

详见[历史文件互斥](verification/history.md#历史文件互斥).

## 日志目录互斥

详见[日志目录互斥](verification/history.md#日志目录互斥).

## 运行日志失效与恢复

详见[运行日志失效与恢复](verification/history.md#运行日志失效与恢复).

## 退出信号与运行日志

详见[退出信号与运行日志](verification/runtime.md#退出信号与运行日志).

## 内置产物分级

详见[内置产物分级](verification/discovery.md#内置产物分级).

## 模块交接

详见[模块交接](verification/architecture.md#模块交接).

## 轮次内配置变化

详见[轮次内配置变化](verification/runtime.md#轮次内配置变化).

## 运行文件保护

详见[运行文件保护](verification/cleanup.md#运行文件保护).

## 运行文件写入与硬链接

详见[运行文件写入与硬链接](verification/history.md#运行文件写入与硬链接).

## 历史追加成功判据

详见[历史追加成功判据](verification/history.md#历史追加成功判据).

## 历史路径切换

详见[历史路径切换](verification/history.md#历史路径切换).

## 运行日志归属与轮转

详见[运行日志归属与轮转](verification/history.md#运行日志归属与轮转).

## 第二轮复审修复验收

详见[第二轮复审修复验收](../testing/reports/verification-repair-rounds-2026-12-17.md#第二轮复审修复验收).

## 第三轮复审修复验收

详见[第三轮复审修复验收](../testing/reports/verification-repair-rounds-2026-12-17.md#第三轮复审修复验收).

## 第四轮复审修复验收

详见[第四轮复审修复验收](../testing/reports/verification-repair-rounds-2026-12-17.md#第四轮复审修复验收).

## 第五轮修复验收表

详见[第五轮修复验收表](../testing/reports/verification-repair-rounds-2026-12-17.md#第五轮修复验收表)。

## 第五轮复审修复验收

详见[第五轮复审修复验收](../testing/reports/verification-repair-rounds-2026-12-17.md#第五轮复审修复验收).

## 第六轮复审修复验收

详见[第六轮复审修复验收](../testing/reports/verification-repair-rounds-2026-12-17.md#第六轮复审修复验收).
