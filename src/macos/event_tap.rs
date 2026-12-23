use std::ffi::c_void;
use std::ptr::NonNull;

use objc2_core_foundation::{CFMachPort, CFRetained, CFRunLoop, kCFRunLoopCommonModes};
use objc2_core_graphics::{
    CGEvent, CGEventMask, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement,
    CGEventTapProxy, CGEventType,
};

/// ポインタのボタンが押されたことだけを監視する。破棄すると監視をやめる。
pub struct ClickTap {
    port: CFRetained<CFMachPort>,
    context: *mut Context,
}

struct Context {
    clicked: fn(),
    port: Option<CFRetained<CFMachPort>>,
}

fn mask(types: &[CGEventType]) -> CGEventMask {
    types.iter().fold(0, |mask, t| mask | 1 << t.0)
}

unsafe extern "C-unwind" fn callback(
    _proxy: CGEventTapProxy,
    event_type: CGEventType,
    event: NonNull<CGEvent>,
    context: *mut c_void,
) -> *mut CGEvent {
    let context = unsafe { &*(context as *const Context) };
    if event_type == CGEventType::TapDisabledByTimeout
        || event_type == CGEventType::TapDisabledByUserInput
    {
        if let Some(port) = &context.port {
            CGEvent::tap_enable(port, true);
        }
    } else {
        (context.clicked)();
    }
    event.as_ptr()
}

impl ClickTap {
    pub fn new(clicked: fn()) -> Result<Self, String> {
        let events = mask(&[
            CGEventType::LeftMouseDown,
            CGEventType::RightMouseDown,
            CGEventType::OtherMouseDown,
        ]);
        let context = Box::into_raw(Box::new(Context {
            clicked,
            port: None,
        }));
        // ListenOnly 以外では、入力監視より強い権限が必要になる。
        let port = unsafe {
            CGEvent::tap_create(
                CGEventTapLocation::HIDEventTap,
                CGEventTapPlacement::TailAppendEventTap,
                CGEventTapOptions::ListenOnly,
                events,
                Some(callback),
                context as *mut c_void,
            )
        };
        let Some(port) = port else {
            drop(unsafe { Box::from_raw(context) });
            return Err("CGEventTapCreate failed".into());
        };
        unsafe { (*context).port = Some(port.clone()) };
        let tap = ClickTap { port, context };
        let source = CFMachPort::new_run_loop_source(None, Some(&tap.port), 0)
            .ok_or("CFMachPortCreateRunLoopSource failed")?;
        CFRunLoop::current()
            .ok_or("CFRunLoopGetCurrent failed")?
            .add_source(Some(&source), unsafe { kCFRunLoopCommonModes });
        CGEvent::tap_enable(&tap.port, true);
        Ok(tap)
    }
}

impl Drop for ClickTap {
    fn drop(&mut self) {
        self.port.invalidate();
        drop(unsafe { Box::from_raw(self.context) });
    }
}
