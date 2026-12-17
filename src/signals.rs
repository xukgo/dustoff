//! daemon 退出信号注册与单调等待控制（Linux `signal-hook`；Windows `SetConsoleCtrlHandler`）。
//!
//! 信号处理器只设置原子退出标志，绝不在回调内执行清理、写日志或释放锁。

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub struct SignalWatcher {
    quit: Arc<AtomicBool>,
    #[cfg(target_os = "linux")]
    ids: Vec<signal_hook::SigId>,
    #[cfg(windows)]
    registered: bool,
}

impl SignalWatcher {
    pub fn install() -> io::Result<Self> {
        #[cfg(target_os = "linux")]
        {
            use signal_hook::consts::{SIGINT, SIGTERM};
            let quit = Arc::new(AtomicBool::new(false));
            let mut ids = Vec::with_capacity(2);
            for sig in [SIGINT, SIGTERM] {
                match signal_hook::flag::register(sig, Arc::clone(&quit)) {
                    Ok(id) => ids.push(id),
                    Err(err) => {
                        for registered in ids {
                            signal_hook::low_level::unregister(registered);
                        }
                        return Err(err);
                    }
                }
            }
            Ok(Self { quit, ids })
        }
        #[cfg(windows)]
        {
            win::install()
        }
        #[cfg(not(any(target_os = "linux", windows)))]
        {
            Ok(Self {
                quit: Arc::new(AtomicBool::new(false)),
            })
        }
    }

    #[cfg(test)]
    fn from_flag(quit: Arc<AtomicBool>) -> Self {
        Self {
            quit,
            #[cfg(target_os = "linux")]
            ids: Vec::new(),
            #[cfg(windows)]
            registered: false,
        }
    }

    pub fn is_quit(&self) -> bool {
        #[cfg(windows)]
        if self.registered && win::global_quit() {
            return true;
        }
        self.quit.load(Ordering::Acquire)
    }

    /// 按单调时钟等待完整间隔；返回 `true` 表示收到退出请求（包括与到期同时可见的情形）。
    pub fn wait_interval(&self, interval: Duration) -> bool {
        if self.is_quit() {
            return true;
        }
        let Some(deadline) = Instant::now().checked_add(interval) else {
            return self.wait_indefinitely();
        };
        const SLICE: Duration = Duration::from_millis(50);
        loop {
            if self.is_quit() {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return self.is_quit();
            }
            let remaining = deadline.saturating_duration_since(now);
            std::thread::sleep(remaining.min(SLICE));
        }
    }

    fn wait_indefinitely(&self) -> bool {
        const SLICE: Duration = Duration::from_millis(200);
        while !self.is_quit() {
            std::thread::sleep(SLICE);
        }
        true
    }
}

impl Drop for SignalWatcher {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        {
            for id in self.ids.drain(..) {
                signal_hook::low_level::unregister(id);
            }
        }
        #[cfg(windows)]
        if self.registered {
            win::uninstall();
        }
    }
}

#[cfg(windows)]
mod win {
    use super::*;
    use windows_sys::Win32::System::Console::{
        CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT, SetConsoleCtrlHandler,
    };

    static WIN_QUIT: AtomicBool = AtomicBool::new(false);

    // SAFETY: 操作系统在独立控制台事件线程中调用，本函数仅执行原子存储，无锁无 I/O。
    #[expect(unsafe_code)]
    unsafe extern "system" fn console_handler(ctrl_type: u32) -> i32 {
        if matches!(
            ctrl_type,
            CTRL_C_EVENT | CTRL_BREAK_EVENT | CTRL_CLOSE_EVENT
        ) {
            WIN_QUIT.store(true, Ordering::Release);
            1
        } else {
            0
        }
    }

    #[expect(unsafe_code)]
    pub(super) fn install() -> io::Result<SignalWatcher> {
        WIN_QUIT.store(false, Ordering::Release);
        // SAFETY: `console_handler` 签名匹配 `PHANDLER_ROUTINE`，且仅做原子写。
        let ok = unsafe { SetConsoleCtrlHandler(Some(console_handler), 1) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(SignalWatcher {
            quit: Arc::new(AtomicBool::new(false)),
            registered: true,
        })
    }

    #[expect(unsafe_code)]
    pub(super) fn uninstall() {
        // SAFETY: 取消先前已注册的静态处理器 `console_handler`。
        let _ = unsafe { SetConsoleCtrlHandler(Some(console_handler), 0) };
    }

    pub(super) fn global_quit() -> bool {
        WIN_QUIT.load(Ordering::Acquire)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monotonic_wait_cancels_promptly_on_quit_and_prioritizes_quit_at_expiry() {
        let flag = Arc::new(AtomicBool::new(false));
        let watcher = SignalWatcher::from_flag(Arc::clone(&flag));

        let sender = Arc::clone(&flag);
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(60));
            sender.store(true, Ordering::Release);
        });
        let started = Instant::now();
        assert!(watcher.wait_interval(Duration::from_secs(24 * 3600)));
        assert!(started.elapsed() < Duration::from_secs(2));
        let _ = handle.join();

        let flag2 = Arc::new(AtomicBool::new(false));
        let w2 = SignalWatcher::from_flag(Arc::clone(&flag2));
        assert!(!w2.wait_interval(Duration::from_millis(10)));
        flag2.store(true, Ordering::Release);
        assert!(w2.wait_interval(Duration::ZERO));
    }

    #[cfg(windows)]
    #[test]
    fn windows_console_handler_installs_and_reads_global_quit_flag()
    -> Result<(), Box<dyn std::error::Error>> {
        let watcher = SignalWatcher::install()?;
        assert!(!watcher.is_quit());
        assert!(!watcher.wait_interval(Duration::from_millis(10)));
        drop(watcher);
        Ok(())
    }
}
