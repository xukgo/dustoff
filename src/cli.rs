//! 命令行定义。未接通的子命令保留参数面以稳定契约，执行时明确返回失败。

use std::path::PathBuf;

use clap::{Parser, Subcommand};

/// Dustoff：按闲置时间清理开发目录中的构建产物。
#[derive(Debug, Parser)]
#[command(
    name = "dustoff",
    version,
    about = "按产物闲置时间清理开发目录中的构建产物"
)]
pub struct Cli {
    /// 显式指定配置文件路径；指定后读取失败不回退默认位置
    #[arg(short = 'c', long = "config", global = true, value_name = "PATH")]
    pub config: Option<PathBuf>,

    /// 提高控制台日志级别（显示 DEBUG）
    #[arg(short = 'v', long = "verbose", global = true)]
    pub verbose: bool,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// 单次扫描与清理（可用 --dry-run 只预演）
    Run {
        /// 只预演：展示将清理的候选，不删除、不写历史
        #[arg(long)]
        dry_run: bool,
    },
    /// 常驻定时循环调度（支持 --dry-run 只预演）
    Daemon {
        /// 只预演模式：按调度循环预演，不删除、不写历史
        #[arg(long)]
        dry_run: bool,
    },
    /// 只读查询清理历史与全文件统计
    History {
        /// 明细显示条数
        #[arg(long, default_value_t = 20)]
        limit: usize,
        /// 显示全部明细
        #[arg(long)]
        all: bool,
        /// 以 JSON 输出
        #[arg(long)]
        json: bool,
    },
    /// 生成带注释的配置模板，初始扫描根为空
    Init {
        /// 允许覆盖已核验的单链接普通配置文件
        #[arg(long)]
        force: bool,
    },
}
