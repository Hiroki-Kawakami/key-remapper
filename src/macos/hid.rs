use std::ffi::{CStr, c_char, c_void};
use std::ptr::NonNull;
use std::sync::OnceLock;

use objc2_core_foundation::{
    CFDictionary, CFNumber, CFRetained, CFRunLoop, CFString, CFType, kCFRunLoopDefaultMode,
};
use objc2_io_kit::{
    IOHIDDevice, IOHIDElement, IOHIDElementType, IOHIDManager, IOHIDValue, IOReturn,
    kIOHIDDeviceUsageKey, kIOHIDDeviceUsagePageKey, kIOHIDElementUsageKey,
    kIOHIDElementUsagePageKey, kIOHIDOptionsTypeNone, kIOHIDOptionsTypeSeizeDevice,
    kIOHIDProductIDKey, kIOHIDProductKey, kIOHIDSerialNumberKey, kIOHIDVendorIDKey,
    kIOReturnSuccess,
};

use super::fn_keys::{Assignments, parse_usage_map};
use super::virtual_hid;

const GENERIC_DESKTOP_PAGE: u32 = 0x01;
const POINTER_USAGE: u32 = 0x01;
const MOUSE_USAGE: u32 = 0x02;
const KEYBOARD_USAGE: u32 = 0x06;
const LED_PAGE: u32 = 0x08;
const CAPS_LOCK_LED_USAGE: u32 = 0x02;
const SERVICE_PLANE: &CStr = c"IOService";
const ITERATE_RECURSIVELY: u32 = 1;

unsafe extern "C" {
    fn IORegistryEntrySearchCFProperty(
        entry: u32,
        plane: *const c_char,
        key: &CFString,
        allocator: *const c_void,
        options: u32,
    ) -> Option<NonNull<CFType>>;
    fn mach_absolute_time() -> u64;
}

pub type DeviceId = usize;

#[derive(Clone, Copy, Debug)]
pub struct Input {
    pub page: u32,
    pub usage: u32,
    pub value: isize,
}

impl Input {
    pub fn is_caps_lock_led(&self) -> bool {
        (self.page, self.usage) == (LED_PAGE, CAPS_LOCK_LED_USAGE)
    }
}

pub struct Handlers {
    pub attached: fn(Device),
    pub detached: fn(DeviceId),
    pub input: fn(DeviceId, Input),
}

static HANDLERS: OnceLock<Handlers> = OnceLock::new();

#[derive(Clone)]
pub struct Device(CFRetained<IOHIDDevice>);

fn cf_string(key: &CStr) -> CFRetained<CFString> {
    CFString::from_str(key.to_str().unwrap())
}

fn usage_matching(keys: [&CStr; 2], page: u32, usage: u32) -> CFRetained<CFDictionary> {
    let keys = keys.map(cf_string);
    let values = [page, usage].map(|v| CFNumber::new_i32(v as i32));
    let matching = CFDictionary::from_slices(&[&*keys[0], &*keys[1]], &[&*values[0], &*values[1]]);
    unsafe { CFRetained::cast_unchecked(matching) }
}

fn device_id(device: NonNull<IOHIDDevice>) -> DeviceId {
    device.as_ptr() as DeviceId
}

impl Device {
    pub fn id(&self) -> DeviceId {
        device_id(CFRetained::as_ptr(&self.0))
    }

    fn int_property(&self, key: &CStr) -> Option<u32> {
        let value = self.0.property(&cf_string(key))?;
        value.downcast_ref::<CFNumber>()?.as_i64().map(|v| v as u32)
    }

    fn string_property(&self, key: &CStr) -> Option<String> {
        let value = self.0.property(&cf_string(key))?;
        Some(value.downcast_ref::<CFString>()?.to_string())
    }

    pub fn vendor_id(&self) -> Option<u32> {
        self.int_property(kIOHIDVendorIDKey)
    }

    pub fn product_id(&self) -> Option<u32> {
        self.int_property(kIOHIDProductIDKey)
    }

    pub fn name(&self) -> String {
        self.string_property(kIOHIDProductKey)
            .unwrap_or_else(|| "(unnamed)".into())
    }

    pub fn is_virtual(&self) -> bool {
        self.string_property(kIOHIDSerialNumberKey)
            .is_some_and(|s| s.starts_with(virtual_hid::SERIAL_NUMBER_PREFIX))
    }

    pub fn has_pointer(&self) -> bool {
        self.0.conforms_to(GENERIC_DESKTOP_PAGE, MOUSE_USAGE)
            || self.0.conforms_to(GENERIC_DESKTOP_PAGE, POINTER_USAGE)
    }

    fn registry_property(&self, key: &str) -> Option<CFRetained<CFType>> {
        let value = unsafe {
            IORegistryEntrySearchCFProperty(
                self.0.service(),
                SERVICE_PLANE.as_ptr(),
                &CFString::from_str(key),
                std::ptr::null(),
                ITERATE_RECURSIVELY,
            )
        }?;
        Some(unsafe { CFRetained::from_raw(value) })
    }

    pub fn assignments(&self) -> Assignments {
        let usage_map = |key| {
            self.registry_property(key)
                .and_then(|v| Some(parse_usage_map(&v.downcast_ref::<CFString>()?.to_string())))
                .unwrap_or_default()
        };
        let standard_function_keys = self
            .registry_property("HIDEventServiceProperties")
            .and_then(|v| {
                let properties = v.downcast_ref::<CFDictionary>()?;
                let properties = unsafe { properties.cast_unchecked::<CFString, CFType>() };
                let mode = properties.get(&CFString::from_static_str("HIDFKeyMode"))?;
                mode.downcast_ref::<CFNumber>()?.as_i64()
            })
            .is_some_and(|mode| mode != 0);
        Assignments {
            function: usage_map("FnFunctionUsageMap"),
            with_fn: usage_map("FnKeyboardUsageMap"),
            standard_function_keys,
        }
    }

    /// 占有すると、入力は他のプロセスにも OS にも届かなくなる。プロセスが終了すれば解除される。
    pub fn open(&self, seize: bool) -> Result<(), String> {
        let options = if seize {
            kIOHIDOptionsTypeSeizeDevice
        } else {
            kIOHIDOptionsTypeNone
        };
        let result = self.0.open(options);
        if result != kIOReturnSuccess {
            return Err(format!("IOHIDDeviceOpen {}: {result:#010x}", self.name()));
        }
        unsafe {
            self.0
                .register_input_value_callback(Some(input_received), self.id() as *mut c_void);
            self.0.schedule_with_run_loop(
                &CFRunLoop::current().unwrap(),
                kCFRunLoopDefaultMode.unwrap(),
            );
        }
        Ok(())
    }

    pub fn set_caps_lock_led(&self, on: bool) {
        let matching = usage_matching(
            [kIOHIDElementUsagePageKey, kIOHIDElementUsageKey],
            LED_PAGE,
            CAPS_LOCK_LED_USAGE,
        );
        let Some(elements) = (unsafe {
            self.0
                .matching_elements(Some(&matching), kIOHIDOptionsTypeNone)
        }) else {
            return;
        };
        let elements = unsafe { elements.cast_unchecked::<IOHIDElement>() };
        for element in elements.iter() {
            if element.r#type() != IOHIDElementType::Output {
                continue;
            }
            let now = unsafe { mach_absolute_time() };
            let value = IOHIDValue::with_integer_value(None, &element, now, on.into());
            let result = self.0.set_value(&element, &value);
            if result != kIOReturnSuccess {
                super::report_error(&format!("caps lock LED of {}: {result:#010x}", self.name()));
            }
        }
    }
}

unsafe extern "C-unwind" fn matched(
    _context: *mut c_void,
    _result: IOReturn,
    _sender: *mut c_void,
    device: NonNull<IOHIDDevice>,
) {
    let device = Device(unsafe { CFRetained::retain(device) });
    (HANDLERS.get().unwrap().attached)(device);
}

unsafe extern "C-unwind" fn removed(
    _context: *mut c_void,
    _result: IOReturn,
    _sender: *mut c_void,
    device: NonNull<IOHIDDevice>,
) {
    (HANDLERS.get().unwrap().detached)(device_id(device));
}

unsafe extern "C-unwind" fn input_received(
    context: *mut c_void,
    _result: IOReturn,
    _sender: *mut c_void,
    value: NonNull<IOHIDValue>,
) {
    let value = unsafe { value.as_ref() };
    let element = value.element();
    let input = Input {
        page: element.usage_page(),
        usage: element.usage(),
        value: value.integer_value(),
    };
    (HANDLERS.get().unwrap().input)(context as DeviceId, input);
}

pub fn watch_keyboards(handlers: Handlers) {
    if HANDLERS.set(handlers).is_err() {
        unreachable!("watch_keyboards is called once");
    }
    let manager = IOHIDManager::new(None, kIOHIDOptionsTypeNone);
    let matching = usage_matching(
        [kIOHIDDeviceUsagePageKey, kIOHIDDeviceUsageKey],
        GENERIC_DESKTOP_PAGE,
        KEYBOARD_USAGE,
    );
    unsafe {
        manager.set_device_matching(Some(&matching));
        manager.register_device_matching_callback(Some(matched), std::ptr::null_mut());
        manager.register_device_removal_callback(Some(removed), std::ptr::null_mut());
        manager.schedule_with_run_loop(
            &CFRunLoop::current().unwrap(),
            kCFRunLoopDefaultMode.unwrap(),
        );
    }
    std::mem::forget(manager);
}
