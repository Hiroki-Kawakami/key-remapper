use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::time::Instant;

use objc2_core_graphics::{CGEventSource, CGEventSourceStateID};

use super::event_tap::ClickTap;
use super::fn_keys::FnKeys;
use super::hid::{self, Device, DeviceId, Input};
use super::virtual_hid::{Client, PointerMotion};
use crate::rule::{Event, Pipeline, SimpleRemap};

const CAPS_LOCK_KEYCODE: u16 = 0x39;

pub struct DeviceMapping {
    pub vendor_id: u32,
    pub product_id: u32,
    pub mapping: Vec<(u32, u32)>,
}

pub struct Mappings {
    pub global: Vec<(u32, u32)>,
    pub devices: Vec<DeviceMapping>,
}

struct Keyboard {
    device: Device,
    pipeline: Pipeline,
    down: HashSet<u32>,
    /// ポインタを兼ねるデバイスだけが持つ、押されているボタン。
    buttons: Option<u32>,
}

struct Waiting {
    device: Device,
    reported: bool,
}

struct Engine {
    client: Client,
    mappings: Mappings,
    taps: Option<Pipeline>,
    click_tap: Option<ClickTap>,
    click_tap_error: bool,
    console_user: Option<u32>,
    keyboards: HashMap<DeviceId, Keyboard>,
    waiting: Vec<Waiting>,
    caps_lock_led: bool,
}

thread_local! {
    static ENGINE: RefCell<Option<Engine>> = const { RefCell::new(None) };
}

fn with_engine<T>(f: impl FnOnce(&mut Engine) -> T) -> T {
    ENGINE.with_borrow_mut(|e| f(e.as_mut().unwrap()))
}

fn is_key(input: &Input) -> bool {
    match input.page {
        0x01 => matches!(input.usage, 0x81..=0xB7),
        0x07 => matches!(input.usage, 0x04..=0xE7),
        0x0C => matches!(input.usage, 0x01..=0x300) && input.usage != 0x238,
        0xFF | 0xFF01 => matches!(input.usage, 0x01..=0xFF),
        _ => false,
    }
}

fn motion(input: &Input) -> Option<PointerMotion> {
    let mut motion = PointerMotion::default();
    let axis = match (input.page, input.usage) {
        (0x01, 0x30) => &mut motion.x,
        (0x01, 0x31) => &mut motion.y,
        (0x01, 0x38) => &mut motion.vertical_wheel,
        (0x0C, 0x238) => &mut motion.horizontal_wheel,
        _ => return None,
    };
    *axis = input.value;
    Some(motion)
}

fn any_key_down() -> bool {
    (0..0x80).any(|keycode| {
        keycode != CAPS_LOCK_KEYCODE
            && CGEventSource::key_state(CGEventSourceStateID::HIDSystemState, keycode)
    })
}

fn console_user() -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata("/dev/console").ok().map(|m| m.uid())
}

impl Mappings {
    fn for_device(&self, vendor_id: Option<u32>, product_id: Option<u32>) -> &[(u32, u32)] {
        self.devices
            .iter()
            .find(|d| vendor_id == Some(d.vendor_id) && product_id == Some(d.product_id))
            .map_or(&self.global, |d| &d.mapping)
    }
}

impl Engine {
    fn send(&mut self, events: Vec<Event>) {
        let now = Instant::now();
        for event in events {
            let output = match &mut self.taps {
                Some(taps) => taps.process(event, now),
                None => vec![event],
            };
            for event in output {
                self.client.post(event);
            }
        }
    }

    fn attach(&mut self, device: Device) {
        if device.is_virtual() {
            if let Err(e) = device.open(false) {
                super::report_error(&e);
            }
            return;
        }
        eprintln!(
            "key-remapper: keyboard attached: {} vendor_id={:?} product_id={:?}",
            device.name(),
            device.vendor_id(),
            device.product_id()
        );
        self.waiting.push(Waiting {
            device,
            reported: false,
        });
        self.seize_waiting();
    }

    /// 押されているキーがある間に占有すると、OS にはそのキーが離されたことが伝わらない。
    fn seize_waiting(&mut self) {
        if self.waiting.is_empty() || any_key_down() {
            return;
        }
        for mut waiting in std::mem::take(&mut self.waiting) {
            if let Err(e) = waiting.device.open(true) {
                if !waiting.reported {
                    super::report_error(&e);
                    waiting.reported = true;
                }
                self.waiting.push(waiting);
                continue;
            }
            self.add_keyboard(waiting.device);
        }
    }

    fn add_keyboard(&mut self, device: Device) {
        let mapping = self
            .mappings
            .for_device(device.vendor_id(), device.product_id());
        let source = device.clone();
        let pipeline = Pipeline::new(vec![
            Box::new(SimpleRemap::new(mapping, &[])),
            Box::new(FnKeys::new(Box::new(move || source.assignments()))),
        ]);
        let buttons = device.has_pointer().then_some(0);
        if buttons.is_some() {
            self.client.enable_pointer();
        }
        device.set_caps_lock_led(self.caps_lock_led);
        self.keyboards.insert(
            device.id(),
            Keyboard {
                device,
                pipeline,
                down: HashSet::new(),
                buttons,
            },
        );
    }

    fn detach(&mut self, id: DeviceId) {
        self.waiting.retain(|w| w.device.id() != id);
        let Some(mut keyboard) = self.keyboards.remove(&id) else {
            return;
        };
        eprintln!(
            "key-remapper: keyboard detached: {}",
            keyboard.device.name()
        );
        // 抜かれたことによるキーの解放で、単独押しと判定されないようにする。
        self.interrupt_taps();
        let now = Instant::now();
        let events: Vec<Event> = keyboard
            .down
            .iter()
            .flat_map(|key| keyboard.pipeline.process(Event::KeyUp(*key), now))
            .collect();
        self.send(events);
        if keyboard.buttons.is_some_and(|b| b != 0) {
            self.client.post_pointer(0, PointerMotion::default());
        }
    }

    fn input(&mut self, id: DeviceId, input: Input) {
        let Some(keyboard) = self.keyboards.get_mut(&id) else {
            if input.is_caps_lock_led() {
                self.set_caps_lock_led(input.value != 0);
            }
            return;
        };
        if let Some(buttons) = &mut keyboard.buttons {
            if input.page == 0x09 && (1..=32).contains(&input.usage) {
                let bit = 1 << (input.usage - 1);
                if input.value != 0 {
                    *buttons |= bit;
                } else {
                    *buttons &= !bit;
                }
                self.client.post_pointer(*buttons, PointerMotion::default());
                return;
            }
            if let Some(motion) = motion(&input) {
                self.client.post_pointer(*buttons, motion);
                return;
            }
        }
        if !is_key(&input) {
            return;
        }
        let key = input.page << 16 | input.usage;
        let event = if input.value != 0 {
            if !keyboard.down.insert(key) {
                return;
            }
            Event::KeyDown(key)
        } else {
            if !keyboard.down.remove(&key) {
                return;
            }
            Event::KeyUp(key)
        };
        let events = keyboard.pipeline.process(event, Instant::now());
        self.send(events);
    }

    fn set_caps_lock_led(&mut self, on: bool) {
        self.caps_lock_led = on;
        for keyboard in self.keyboards.values() {
            keyboard.device.set_caps_lock_led(on);
        }
    }

    fn interrupt_taps(&mut self) {
        if let Some(taps) = &mut self.taps {
            taps.process(Event::Pointer, Instant::now());
        }
    }

    /// イベントタップは作成時のログインセッションに属するので、ユーザーが変わったら作り直す。
    fn update_click_tap(&mut self) {
        if self.taps.is_none() {
            return;
        }
        let user = console_user();
        if self.click_tap.is_some() && self.console_user == user {
            return;
        }
        self.console_user = user;
        self.click_tap = None;
        match ClickTap::new(|| with_engine(Engine::interrupt_taps)) {
            Ok(tap) => {
                self.click_tap = Some(tap);
                self.click_tap_error = false;
            }
            Err(e) => {
                if !self.click_tap_error {
                    super::report_error(&e);
                }
                self.click_tap_error = true;
            }
        }
    }
}

pub fn start(client: Client, mappings: Mappings, taps: Option<Pipeline>) {
    ENGINE.set(Some(Engine {
        client,
        mappings,
        taps,
        click_tap: None,
        click_tap_error: false,
        console_user: None,
        keyboards: HashMap::new(),
        waiting: Vec::new(),
        caps_lock_led: false,
    }));
    hid::watch_keyboards(hid::Handlers {
        attached: |device| with_engine(|e| e.attach(device)),
        detached: |id| with_engine(|e| e.detach(id)),
        input: |id, input| with_engine(|e| e.input(id, input)),
    });
}

/// 定期的に呼ぶ。占有を待っているキーボードがあれば `true` を返す。
pub fn tick() -> bool {
    with_engine(|e| {
        e.seize_waiting();
        e.update_click_tap();
        !e.waiting.is_empty()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_mapping_is_selected_by_id() {
        let mappings = Mappings {
            global: vec![(1, 2)],
            devices: vec![DeviceMapping {
                vendor_id: 10,
                product_id: 20,
                mapping: vec![(1, 3)],
            }],
        };
        assert_eq!(mappings.for_device(Some(10), Some(20)), [(1, 3)]);
        assert_eq!(mappings.for_device(Some(10), Some(21)), [(1, 2)]);
        assert_eq!(mappings.for_device(None, None), [(1, 2)]);
    }

    #[test]
    fn ignores_non_key_usages() {
        let input = |page, usage| Input {
            page,
            usage,
            value: 1,
        };
        assert!(is_key(&input(0x07, 0x04)));
        assert!(is_key(&input(0x01, 0x9B)));
        assert!(!is_key(&input(0x07, 0x01)));
        assert!(!is_key(&input(0x07, 0xFFFF_FFFF)));
        assert!(!is_key(&input(0x01, 0x30)));
        assert!(!is_key(&input(0x0C, 0x238)));
    }
}
