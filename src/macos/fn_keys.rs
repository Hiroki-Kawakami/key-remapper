use std::collections::HashMap;
use std::time::Instant;

use super::keys::FN;
use crate::rule::{Event, Rule};

#[derive(Default)]
pub struct Assignments {
    /// ファンクションキーと、その特殊機能の対応。
    pub function: Vec<(u32, u32)>,
    /// fn を押している間だけ有効な対応。
    pub with_fn: Vec<(u32, u32)>,
    /// `true` なら、fn を押したときだけ特殊機能を送る。
    pub standard_function_keys: bool,
}

/// `HIDFKeyMode` などの変更に追従するため、割り当てはキーを押すたびに `read` で読む。
pub struct FnKeys {
    read: Box<dyn Fn() -> Assignments>,
    fn_down: bool,
    active: HashMap<u32, u32>,
}

/// `"0x0007003a,0x00ff0005,..."` のように、変換元と変換先が交互に並ぶ。
pub fn parse_usage_map(text: &str) -> Vec<(u32, u32)> {
    let usages: Vec<u32> = text
        .split(',')
        .map_while(|s| u32::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok())
        .collect();
    usages
        .as_chunks()
        .0
        .iter()
        .map(|[from, to]| (*from, *to))
        .collect()
}

fn is_function_key(key: u32) -> bool {
    matches!(key, 0x0007_003A..=0x0007_0045 | 0x0007_0068..=0x0007_0073)
}

fn find(map: &[(u32, u32)], key: u32) -> Option<u32> {
    map.iter().find(|(from, _)| *from == key).map(|(_, to)| *to)
}

impl FnKeys {
    pub fn new(read: Box<dyn Fn() -> Assignments>) -> Self {
        FnKeys {
            read,
            fn_down: false,
            active: HashMap::new(),
        }
    }

    fn convert(&self, key: u32) -> u32 {
        if !self.fn_down && !is_function_key(key) {
            return key;
        }
        let assignments = (self.read)();
        let function = (self.fn_down == assignments.standard_function_keys)
            .then(|| find(&assignments.function, key))
            .flatten();
        let with_fn = self
            .fn_down
            .then(|| find(&assignments.with_fn, key))
            .flatten();
        function.or(with_fn).unwrap_or(key)
    }
}

impl Rule for FnKeys {
    fn remap(&mut self, event: Event, _now: Instant) -> Vec<Event> {
        vec![match event {
            Event::KeyDown(FN) => {
                self.fn_down = true;
                event
            }
            Event::KeyUp(FN) => {
                self.fn_down = false;
                event
            }
            Event::KeyDown(key) => {
                let converted = self.convert(key);
                self.active.insert(key, converted);
                Event::KeyDown(converted)
            }
            Event::KeyUp(key) => Event::KeyUp(self.active.remove(&key).unwrap_or(key)),
            Event::Pointer => event,
        }]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const F1: u32 = 0x0007_003A;
    const F5: u32 = 0x0007_003E;
    const BRIGHTNESS: u32 = 0x00FF_0005;
    const LEFT: u32 = 0x0007_0050;
    const HOME: u32 = 0x0007_004A;

    fn rule(standard_function_keys: bool) -> FnKeys {
        FnKeys::new(Box::new(move || Assignments {
            function: vec![(F1, BRIGHTNESS)],
            with_fn: vec![(LEFT, HOME)],
            standard_function_keys,
        }))
    }

    fn press(rule: &mut FnKeys, key: u32) -> [Vec<Event>; 2] {
        let now = Instant::now();
        [
            rule.remap(Event::KeyDown(key), now),
            rule.remap(Event::KeyUp(key), now),
        ]
    }

    fn pressed(key: u32) -> [Vec<Event>; 2] {
        [vec![Event::KeyDown(key)], vec![Event::KeyUp(key)]]
    }

    #[test]
    fn parses_usage_map() {
        assert_eq!(
            parse_usage_map("0x0007003a,0x00ff0005,0x00070041,0x000C00CD"),
            [(F1, BRIGHTNESS), (0x0007_0041, 0x000C_00CD)]
        );
        assert_eq!(parse_usage_map(""), []);
    }

    #[test]
    fn sends_special_function_without_fn() {
        let mut rule = rule(false);
        assert_eq!(press(&mut rule, F1), pressed(BRIGHTNESS));
        assert_eq!(press(&mut rule, F5), pressed(F5));
        assert_eq!(press(&mut rule, LEFT), pressed(LEFT));
    }

    #[test]
    fn sends_function_key_with_fn() {
        let mut rule = rule(false);
        rule.remap(Event::KeyDown(FN), Instant::now());
        assert_eq!(press(&mut rule, F1), pressed(F1));
        assert_eq!(press(&mut rule, LEFT), pressed(HOME));
    }

    #[test]
    fn standard_function_keys_inverts_fn() {
        let mut rule = rule(true);
        assert_eq!(press(&mut rule, F1), pressed(F1));
        rule.remap(Event::KeyDown(FN), Instant::now());
        assert_eq!(press(&mut rule, F1), pressed(BRIGHTNESS));
    }

    #[test]
    fn releases_what_was_pressed_even_if_fn_changes() {
        let mut rule = rule(false);
        let now = Instant::now();
        rule.remap(Event::KeyDown(FN), now);
        rule.remap(Event::KeyDown(LEFT), now);
        rule.remap(Event::KeyUp(FN), now);
        assert_eq!(rule.remap(Event::KeyUp(LEFT), now), [Event::KeyUp(HOME)]);
    }
}
