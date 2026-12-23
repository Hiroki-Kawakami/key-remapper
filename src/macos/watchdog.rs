use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// メインスレッドが止まったら、プロセスを終了してキーボードの占有を解く。
pub struct Watchdog(Arc<Mutex<Instant>>);

impl Watchdog {
    pub fn start(limit: Duration) -> Self {
        let last = Arc::new(Mutex::new(Instant::now()));
        std::thread::spawn({
            let last = last.clone();
            move || {
                loop {
                    std::thread::sleep(limit / 5);
                    if last.lock().unwrap().elapsed() > limit {
                        super::report_error("main thread is not responding");
                        std::process::exit(1);
                    }
                }
            }
        });
        Watchdog(last)
    }

    pub fn beat(&self) {
        *self.0.lock().unwrap() = Instant::now();
    }
}
