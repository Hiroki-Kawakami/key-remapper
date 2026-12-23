use std::os::unix::process::CommandExt;
use std::process::Command;
use std::time::Duration;

use objc2_io_kit::{IOHIDAccessType, IOHIDCheckAccess, IOHIDRequestAccess, IOHIDRequestType};

const RETRY_INTERVAL: Duration = Duration::from_secs(3);
const WAITING_ENV: &str = "KEY_REMAPPER_WAITING_FOR_ACCESS";
const SETTINGS_URL: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_ListenEvent";

fn granted() -> bool {
    IOHIDCheckAccess(IOHIDRequestType::ListenEvent) == IOHIDAccessType::Granted
}

/// 入力監視が許可されるまで戻らない。
pub fn wait() -> Result<(), String> {
    if granted() {
        return Ok(());
    }
    if std::env::var_os(WAITING_ENV).is_none() {
        super::report_error("waiting for Input Monitoring permission");
    }
    std::thread::sleep(RETRY_INTERVAL);
    // 許可の状態はプロセスごとにキャッシュされ、起動し直すまで変わらない。
    let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    let error = Command::new(exe)
        .args(std::env::args_os().skip(1))
        .env(WAITING_ENV, "1")
        .exec();
    Err(format!("exec: {error}"))
}

/// macOS は許可を求めるダイアログを出さず、入力監視の一覧にオフで登録するだけなので、設定画面を開く。
pub fn request() -> Result<(), String> {
    if granted() || IOHIDRequestAccess(IOHIDRequestType::ListenEvent) {
        return Ok(());
    }
    let status = Command::new("/usr/bin/open")
        .arg(SETTINGS_URL)
        .status()
        .map_err(|e| format!("open: {e}"))?;
    if !status.success() {
        return Err(format!("open {SETTINGS_URL}: {status}"));
    }
    Ok(())
}
