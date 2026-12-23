mod access;
mod engine;
mod event_tap;
mod fn_keys;
mod hid;
mod keys;
mod virtual_hid;
mod watchdog;

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use objc2_core_foundation::{CFRunLoop, kCFRunLoopDefaultMode};
use serde::Deserialize;

pub use access::request as request_access;

use crate::config::{self, RemapEntry, TapEntry};
use crate::rule::Pipeline;
use engine::{DeviceMapping, Mappings};
use watchdog::Watchdog;

const TICK_SECONDS: f64 = 1.0;
const WAITING_TICK_SECONDS: f64 = 0.1;
const WATCHDOG_LIMIT: Duration = Duration::from_secs(5);

unsafe extern "C" {
    fn geteuid() -> u32;
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    #[serde(default)]
    keyboard_type: KeyboardType,
    #[serde(default)]
    remap: Vec<RemapEntry>,
    #[serde(default)]
    device: Vec<DeviceConfig>,
    #[serde(default)]
    tap: Vec<TapEntry>,
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum KeyboardType {
    #[default]
    Ansi = 40,
    Iso = 41,
    Jis = 42,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeviceConfig {
    vendor_id: u32,
    product_id: u32,
    #[serde(default)]
    remap: Vec<RemapEntry>,
}

fn merge(global: &[(u32, u32)], device: &[(u32, u32)]) -> Vec<(u32, u32)> {
    let mut merged: Vec<(u32, u32)> = global
        .iter()
        .copied()
        .filter(|(src, _)| !device.iter().any(|(s, _)| s == src))
        .collect();
    merged.extend_from_slice(device);
    merged
}

pub fn report_error(message: &str) {
    eprintln!("key-remapper: {message}");
}

/// 登録しておかないと、仮想キーボードの配列を尋ねるキーボード設定アシスタントが開く。
fn register_keyboard_type(keyboard_type: KeyboardType) -> Result<(), String> {
    let device = format!("{}-{}-0", virtual_hid::PRODUCT_ID, virtual_hid::VENDOR_ID);
    let status = Command::new("/usr/bin/defaults")
        .args([
            "write",
            "/Library/Preferences/com.apple.keyboardtype",
            "keyboardtype",
            "-dict-add",
            &device,
            "-int",
            &(keyboard_type as i32).to_string(),
        ])
        .status()
        .map_err(|e| format!("defaults: {e}"))?;
    if !status.success() {
        return Err(format!("defaults write com.apple.keyboardtype: {status}"));
    }
    Ok(())
}

pub fn run(path: &Path) -> Result<(), String> {
    let config: Config = config::load(path)?;
    if let Some(e) = config
        .remap
        .iter()
        .chain(config.device.iter().flat_map(|d| &d.remap))
        .find(|e| e.is_final)
    {
        return Err(format!(
            "remap.final is not supported on macOS (from = {})",
            e.from
        ));
    }
    let global = config::remap_pairs(&config.remap, keys::HID_USAGES)?;
    let devices = config
        .device
        .iter()
        .map(|d| {
            let device = config::remap_pairs(&d.remap, keys::HID_USAGES)?;
            Ok(DeviceMapping {
                vendor_id: d.vendor_id,
                product_id: d.product_id,
                mapping: merge(&global, &device),
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    if let Some(e) = config.tap.iter().find(|e| e.hold.is_some()) {
        return Err(format!(
            "tap.hold is not supported on macOS (key = {})",
            e.key
        ));
    }
    let taps = config::tap_rules(&config.tap, keys::HID_USAGES)?;
    let taps = (!taps.is_empty()).then(|| Pipeline::new(taps));

    if unsafe { geteuid() } != 0 {
        return Err("must run as root".into());
    }
    access::wait()?;
    if let Err(e) = register_keyboard_type(config.keyboard_type) {
        report_error(&e);
    }
    let client = virtual_hid::Client::connect()?;

    let watchdog = Watchdog::start(WATCHDOG_LIMIT);
    engine::start(client, Mappings { global, devices }, taps);
    loop {
        watchdog.beat();
        let interval = if engine::tick() {
            WAITING_TICK_SECONDS
        } else {
            TICK_SECONDS
        };
        CFRunLoop::run_in_mode(unsafe { kCFRunLoopDefaultMode }, interval, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_mapping_overrides_global() {
        assert_eq!(merge(&[(1, 2), (3, 4)], &[(1, 5)]), [(3, 4), (1, 5)]);
    }

    #[test]
    fn keyboard_type_defaults_to_ansi() {
        let config: Config = toml::from_str("").unwrap();
        assert_eq!(config.keyboard_type as i32, 40);
        let config: Config = toml::from_str("keyboard_type = \"jis\"").unwrap();
        assert_eq!(config.keyboard_type as i32, 42);
    }
}
