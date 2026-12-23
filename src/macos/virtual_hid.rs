//! Karabiner-DriverKit-VirtualHIDDevice のデーモンと通信するクライアント。
//! プロトコル: https://github.com/pqrs-org/Karabiner-DriverKit-VirtualHIDDevice

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::rule::Event;

pub const SERIAL_NUMBER_PREFIX: &str = "pqrs.org:";
// 実在の製品の ID を使うと、OS がその製品の割り当てでファンクションキーを変換してしまう。
pub const VENDOR_ID: u64 = 0x16C0;
pub const PRODUCT_ID: u64 = 0x27DB;

const SOCKET_PATH: &str =
    "/Library/Application Support/org.pqrs/tmp/rootonly/karabiner_virtual_hid_device_service.sock";
const PROTOCOL_VERSION: u16 = 7;
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(3);
const RETRY_INTERVAL: Duration = Duration::from_secs(1);
const READY_POLL_INTERVAL: Duration = Duration::from_millis(100);
const READY_WARNING_AFTER: Duration = Duration::from_secs(10);
const MAX_FRAME_SIZE: usize = 4096;
const MAX_KEYS: usize = 32;

const FRAME_HEARTBEAT: u8 = 0;
const FRAME_USER_DATA: u8 = 1;
const FRAME_REQUEST: u8 = 4;
const FRAME_RESPONSE: u8 = 5;

const KEYBOARD_INITIALIZE: u8 = 0;
const POINTING_INITIALIZE: u8 = 3;
const POST_POINTING_REPORT: u8 = 11;

const DRIVER_ACTIVATED: u8 = 1;
const DRIVER_CONNECTED: u8 = 2;
const DRIVER_VERSION_MISMATCHED: u8 = 3;
const KEYBOARD_READY: u8 = 4;

#[derive(Default)]
struct Status {
    driver_activated: AtomicBool,
    driver_connected: AtomicBool,
    driver_version_mismatched: AtomicBool,
    keyboard_ready: AtomicBool,
}

struct Connection {
    stream: UnixStream,
    next_request_id: u64,
}

pub struct Client {
    connection: Arc<Mutex<Connection>>,
    keys: Keys,
}

#[derive(Clone, Copy, Default)]
pub struct PointerMotion {
    pub x: isize,
    pub y: isize,
    pub vertical_wheel: isize,
    pub horizontal_wheel: isize,
}

/// 複数のキーボードで同じキーが押されている間は、全部離されるまで押されたままにする。
#[derive(Default)]
struct Keys(BTreeMap<u32, usize>);

/// 接続を失うと入力を送れなくなるので、終了してキーボードの占有を解く。
fn abort(message: &str) -> ! {
    super::report_error(message);
    std::process::exit(1);
}

fn frame(frame_type: u8, request_id: Option<u64>, payload: &[u8]) -> Vec<u8> {
    let mut body = vec![frame_type];
    if let Some(id) = request_id {
        body.extend(id.to_be_bytes());
    }
    body.extend(payload);
    let mut frame = (body.len() as u32).to_be_bytes().to_vec();
    frame.extend(body);
    frame
}

/// 応答が必要なフレームならその ID と、続く状態通知の列を返す。
fn parse_body(body: &[u8]) -> (Option<u64>, &[u8]) {
    match body.split_first() {
        Some((&FRAME_USER_DATA, rest)) => (None, rest),
        Some((&frame_type @ (FRAME_REQUEST | FRAME_RESPONSE), rest)) => {
            let Some((id, rest)) = rest.split_first_chunk::<8>() else {
                return (None, &[]);
            };
            let id = (frame_type == FRAME_REQUEST).then(|| u64::from_be_bytes(*id));
            (id, rest)
        }
        _ => (None, &[]),
    }
}

impl Status {
    fn update(&self, notifications: &[u8]) {
        for [kind, value] in notifications.as_chunks().0 {
            let value = *value != 0;
            match *kind {
                DRIVER_ACTIVATED => self.driver_activated.store(value, Ordering::Relaxed),
                DRIVER_CONNECTED => self.driver_connected.store(value, Ordering::Relaxed),
                DRIVER_VERSION_MISMATCHED => self
                    .driver_version_mismatched
                    .store(value, Ordering::Relaxed),
                KEYBOARD_READY if !value && self.keyboard_ready.load(Ordering::Relaxed) => {
                    abort("virtual keyboard is no longer ready")
                }
                KEYBOARD_READY => self.keyboard_ready.store(value, Ordering::Relaxed),
                _ => {}
            }
        }
    }

    fn describe(&self) -> String {
        format!(
            "driver activated={} connected={} version_mismatched={}",
            self.driver_activated.load(Ordering::Relaxed),
            self.driver_connected.load(Ordering::Relaxed),
            self.driver_version_mismatched.load(Ordering::Relaxed)
        )
    }
}

impl Connection {
    fn write(&mut self, bytes: &[u8]) {
        if let Err(e) = self.stream.write_all(bytes) {
            abort(&format!("virtual keyboard service: write: {e}"));
        }
    }

    fn request(&mut self, request: u8, payload: &[u8]) {
        let mut data = PROTOCOL_VERSION.to_le_bytes().to_vec();
        data.push(request);
        data.extend(payload);
        let id = self.next_request_id;
        self.next_request_id += 1;
        self.write(&frame(FRAME_REQUEST, Some(id), &data));
    }
}

fn read_frames(mut stream: UnixStream, connection: &Mutex<Connection>, status: &Status) -> String {
    loop {
        let mut header = [0; 4];
        if let Err(e) = stream.read_exact(&mut header) {
            return e.to_string();
        }
        let size = u32::from_be_bytes(header) as usize;
        if size > MAX_FRAME_SIZE {
            return format!("frame too large: {size}");
        }
        let mut body = vec![0; size];
        if let Err(e) = stream.read_exact(&mut body) {
            return e.to_string();
        }
        let (request_id, notifications) = parse_body(&body);
        if request_id.is_some() {
            let response = frame(FRAME_RESPONSE, request_id, &[]);
            connection.lock().unwrap().write(&response);
        }
        status.update(notifications);
    }
}

fn connect_stream() -> UnixStream {
    let mut reported = false;
    loop {
        match UnixStream::connect(SOCKET_PATH) {
            Ok(stream) => return stream,
            Err(e) if !reported => {
                super::report_error(&format!("waiting for virtual keyboard service: {e}"));
                reported = true;
            }
            Err(_) => {}
        }
        std::thread::sleep(RETRY_INTERVAL);
    }
}

impl Client {
    /// 仮想キーボードが使えるようになるまで戻らない。
    pub fn connect() -> Result<Self, String> {
        let stream = connect_stream();
        let reader = stream.try_clone().map_err(|e| format!("try_clone: {e}"))?;
        let connection = Arc::new(Mutex::new(Connection {
            stream,
            next_request_id: 1,
        }));
        let status = Arc::new(Status::default());

        std::thread::spawn({
            let (connection, status) = (connection.clone(), status.clone());
            move || {
                let reason = read_frames(reader, &connection, &status);
                abort(&format!("virtual keyboard service: {reason}"));
            }
        });
        std::thread::spawn({
            let connection = connection.clone();
            move || {
                loop {
                    let heartbeat = frame(FRAME_HEARTBEAT, None, &[]);
                    connection.lock().unwrap().write(&heartbeat);
                    std::thread::sleep(HEARTBEAT_INTERVAL);
                }
            }
        });

        let country_code = 0u64;
        let parameters = [VENDOR_ID, PRODUCT_ID, country_code].map(u64::to_le_bytes);
        connection
            .lock()
            .unwrap()
            .request(KEYBOARD_INITIALIZE, parameters.as_flattened());

        let started = Instant::now();
        let mut reported = false;
        while !status.keyboard_ready.load(Ordering::Relaxed) {
            if !reported && started.elapsed() > READY_WARNING_AFTER {
                super::report_error(&format!(
                    "waiting for virtual keyboard: {}",
                    status.describe()
                ));
                reported = true;
            }
            std::thread::sleep(READY_POLL_INTERVAL);
        }
        Ok(Client {
            connection,
            keys: Keys::default(),
        })
    }

    pub fn post(&mut self, event: Event) {
        if let Some(page) = self.keys.apply(event)
            && let Some((request, report)) = self.keys.report(page)
        {
            self.connection.lock().unwrap().request(request, &report);
        }
    }

    pub fn enable_pointer(&self) {
        self.connection
            .lock()
            .unwrap()
            .request(POINTING_INITIALIZE, &[]);
    }

    pub fn post_pointer(&self, buttons: u32, motion: PointerMotion) {
        let mut connection = self.connection.lock().unwrap();
        for report in pointer_reports(buttons, motion) {
            connection.request(POST_POINTING_REPORT, &report);
        }
    }
}

/// レポートの各軸は8ビットなので、大きな移動量は分割する。
fn pointer_reports(buttons: u32, motion: PointerMotion) -> Vec<[u8; 8]> {
    let mut rest = [
        motion.x,
        motion.y,
        motion.vertical_wheel,
        motion.horizontal_wheel,
    ];
    let mut reports = Vec::new();
    loop {
        let mut report = [0; 8];
        report[..4].copy_from_slice(&buttons.to_le_bytes());
        for (axis, byte) in rest.iter_mut().zip(&mut report[4..]) {
            let step = (*axis).clamp(-127, 127);
            *axis -= step;
            *byte = step as i8 as u8;
        }
        reports.push(report);
        if rest == [0; 4] {
            return reports;
        }
    }
}

impl Keys {
    /// 押されているキーの集合が変わったら、その Usage Page を返す。
    fn apply(&mut self, event: Event) -> Option<u32> {
        match event {
            Event::KeyDown(key) => {
                let count = self.0.entry(key).or_insert(0);
                *count += 1;
                (*count == 1).then_some(key >> 16)
            }
            Event::KeyUp(key) => {
                let count = self.0.get_mut(&key)?;
                *count -= 1;
                if *count > 0 {
                    return None;
                }
                self.0.remove(&key);
                Some(key >> 16)
            }
            Event::Pointer => None,
        }
    }

    fn report(&self, page: u32) -> Option<(u8, Vec<u8>)> {
        let (request, report_id) = match page {
            0x07 => (6, 1),
            0x0C => (7, 2),
            0xFF01 => (8, 4),
            0xFF => (9, 3),
            0x01 => (10, 7),
            _ => return None,
        };
        let mut report = vec![report_id];
        let is_modifier = |usage: u32| page == 0x07 && (0xE0..=0xE7).contains(&usage);
        let usages = || {
            self.0
                .keys()
                .filter(|k| *k >> 16 == page)
                .map(|k| k & 0xFFFF)
        };
        if page == 0x07 {
            let modifiers = usages()
                .filter(|u| is_modifier(*u))
                .fold(0u8, |bits, u| bits | 1 << (u - 0xE0));
            report.extend([modifiers, 0]);
        }
        let mut keys = [[0; 2]; MAX_KEYS];
        for (slot, usage) in keys.iter_mut().zip(usages().filter(|u| !is_modifier(*u))) {
            *slot = (usage as u16).to_le_bytes();
        }
        report.extend(keys.as_flattened());
        Some((request, report))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: u32 = 0x0007_0004;
    const LEFT_SHIFT: u32 = 0x0007_00E1;
    const VOLUME_UP: u32 = 0x000C_00E9;

    #[test]
    fn frames_have_big_endian_length_and_id() {
        assert_eq!(frame(FRAME_HEARTBEAT, None, &[]), [0, 0, 0, 1, 0]);
        assert_eq!(
            frame(FRAME_REQUEST, Some(2), &[9]),
            [0, 0, 0, 10, 4, 0, 0, 0, 0, 0, 0, 0, 2, 9]
        );
    }

    #[test]
    fn only_requests_need_response() {
        let body = |t| [t, 0, 0, 0, 0, 0, 0, 0, 3, KEYBOARD_READY, 1];
        let notifications: &[u8] = &[KEYBOARD_READY, 1];
        assert_eq!(parse_body(&body(FRAME_REQUEST)), (Some(3), notifications));
        assert_eq!(parse_body(&body(FRAME_RESPONSE)), (None, notifications));
        assert_eq!(
            parse_body(&[FRAME_USER_DATA, KEYBOARD_READY, 1]),
            (None, notifications)
        );
        assert_eq!(parse_body(&[FRAME_HEARTBEAT]), (None, [].as_slice()));
        assert_eq!(parse_body(&[FRAME_REQUEST, 0]), (None, [].as_slice()));
    }

    #[test]
    fn keyboard_report_separates_modifiers() {
        let mut keys = Keys::default();
        keys.apply(Event::KeyDown(LEFT_SHIFT));
        assert_eq!(keys.apply(Event::KeyDown(A)), Some(0x07));
        let (request, report) = keys.report(0x07).unwrap();
        assert_eq!(request, 6);
        assert_eq!(report.len(), 67);
        assert_eq!(report[..6], [1, 0x02, 0, 0x04, 0, 0]);
    }

    #[test]
    fn pages_are_reported_separately() {
        let mut keys = Keys::default();
        keys.apply(Event::KeyDown(A));
        assert_eq!(keys.apply(Event::KeyDown(VOLUME_UP)), Some(0x0C));
        let (request, report) = keys.report(0x0C).unwrap();
        assert_eq!(request, 7);
        assert_eq!(report.len(), 65);
        assert_eq!(report[..5], [2, 0xE9, 0, 0, 0]);
    }

    #[test]
    fn key_stays_down_until_every_keyboard_releases_it() {
        let mut keys = Keys::default();
        assert_eq!(keys.apply(Event::KeyDown(A)), Some(0x07));
        assert_eq!(keys.apply(Event::KeyDown(A)), None);
        assert_eq!(keys.apply(Event::KeyUp(A)), None);
        assert_eq!(keys.apply(Event::KeyUp(A)), Some(0x07));
        assert_eq!(keys.apply(Event::KeyUp(A)), None);
    }

    #[test]
    fn large_motion_is_split() {
        let motion = PointerMotion {
            x: 200,
            y: -1,
            ..Default::default()
        };
        assert_eq!(
            pointer_reports(1, motion),
            [[1, 0, 0, 0, 127, 0xFF, 0, 0], [1, 0, 0, 0, 73, 0, 0, 0]]
        );
        assert_eq!(pointer_reports(0, PointerMotion::default()), [[0; 8]]);
    }
}
