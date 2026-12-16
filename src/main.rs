//! Dustoff 入口：解析命令行、分发子命令、转换退出码。业务逻辑位于库模块中。

mod cli;
mod config;
mod discovery;
mod evaluate;
mod license;
mod lock;
mod platform;
mod project;
mod report;
mod rules;
mod runlog;
mod runner;

use std::process::ExitCode;

use clap::Parser;

fn main() -> ExitCode {
    match cli::Cli::try_parse() {
        Ok(cli) => ExitCode::from(runner::dispatch(cli)),
        Err(err) => {
            let _ = err.print();
            // 帮助与版本信息成功返回 0；参数错误归为整体失败 1。
            ExitCode::from(if err.use_stderr() {
                runner::EXIT_OVERALL
            } else {
                runner::EXIT_OK
            })
        }
    }
}
