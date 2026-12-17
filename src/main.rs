//! Dustoff 入口：解析命令行、分发子命令、转换退出码。业务逻辑位于库模块中。

mod cli;
mod config;
mod discovery;
mod display;
mod evaluate;
mod execute;
mod history;
mod license;
mod lock;
mod manifest;
mod mounts;
mod ownership;
mod platform;
mod project;
mod report;
mod rules;
mod runlog;
mod runner;
mod shield;
mod signals;
#[cfg(all(test, target_os = "linux"))]
mod testkit;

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
