//! Main-run-loop observers and a session-owned AC-only idle sleep assertion.
use objc2::{
    rc::Retained,
    runtime::{NSObjectProtocol, ProtocolObject},
};
use objc2_app_kit::{NSWorkspace, NSWorkspaceDidWakeNotification};
use objc2_foundation::{ns_string, NSNotification, NSNotificationCenter, NSString};
use std::{
    ffi::c_void,
    ptr::{null_mut, NonNull},
    sync::atomic::{AtomicBool, Ordering},
};
use tokio::sync::Notify;

pub static WAKE: Notify = Notify::const_new();
pub static POWER_CHANGED: Notify = Notify::const_new();
static MONITORING: AtomicBool = AtomicBool::new(false);

type CF = *const c_void;
#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IOPSCopyPowerSourcesInfo() -> CF;
    fn IOPSGetProvidingPowerSourceType(info: CF) -> CF;
    fn IOPSNotificationCreateRunLoopSource(
        callback: extern "C" fn(*mut c_void),
        context: *mut c_void,
    ) -> CF;
    fn IOPMAssertionCreateWithName(kind: CF, level: u32, reason: CF, id: *mut u32) -> i32;
    fn IOPMAssertionRelease(id: u32) -> i32;
}
#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRelease(obj: CF);
    fn CFEqual(a: CF, b: CF) -> u8;
    fn CFRunLoopGetMain() -> CF;
    fn CFRunLoopAddSource(run_loop: CF, source: CF, mode: CF);
    fn CFRunLoopSourceInvalidate(source: CF);
    static kCFRunLoopCommonModes: CF;
}

extern "C" fn changed(_: *mut c_void) {
    POWER_CHANGED.notify_one();
}

pub struct Monitor {
    center: Retained<NSNotificationCenter>,
    observer: Retained<ProtocolObject<dyn NSObjectProtocol>>,
    source: CF,
}
impl Monitor {
    pub fn install() -> Self {
        let center = NSWorkspace::sharedWorkspace().notificationCenter();
        let block = block2::RcBlock::new(|_: NonNull<NSNotification>| WAKE.notify_one());
        // No UI or network work inside either callback. The receiver owns cleanup.
        unsafe {
            let observer = center.addObserverForName_object_queue_usingBlock(
                Some(NSWorkspaceDidWakeNotification),
                None,
                None,
                &block,
            );
            let source = IOPSNotificationCreateRunLoopSource(changed, null_mut());
            if !source.is_null() {
                CFRunLoopAddSource(CFRunLoopGetMain(), source, kCFRunLoopCommonModes);
                MONITORING.store(true, Ordering::Release);
            } else {
                tracing::warn!("Power notifications unavailable; leaving sleep settings unchanged");
            }
            Self {
                center,
                observer,
                source,
            }
        }
    }
}
impl Drop for Monitor {
    fn drop(&mut self) {
        MONITORING.store(false, Ordering::Release);
        unsafe {
            self.center.removeObserver(self.observer.as_ref());
            if !self.source.is_null() {
                CFRunLoopSourceInvalidate(self.source);
                CFRelease(self.source);
            }
        }
    }
}

fn cf(s: &NSString) -> CF {
    std::ptr::from_ref(s).cast()
}
fn on_ac() -> bool {
    if !MONITORING.load(Ordering::Acquire) {
        return false;
    }
    unsafe {
        let info = IOPSCopyPowerSourcesInfo();
        if info.is_null() {
            return false;
        }
        let kind = IOPSGetProvidingPowerSourceType(info);
        let ac = !kind.is_null() && CFEqual(kind, cf(ns_string!("AC Power"))) != 0;
        CFRelease(info);
        ac
    }
}

#[derive(Default)]
pub struct IdleGuard(Option<u32>);
impl IdleGuard {
    pub fn update(&mut self, connected: bool) {
        if !connected || !on_ac() {
            if let Some(id) = self.0 {
                let rc = unsafe { IOPMAssertionRelease(id) };
                if rc == 0 {
                    self.0 = None;
                } else {
                    tracing::warn!("Cannot release idle assertion: {rc}");
                }
            }
        } else if self.0.is_none() {
            let mut id = 0;
            let rc = unsafe {
                IOPMAssertionCreateWithName(
                    cf(ns_string!("PreventUserIdleSystemSleep")),
                    255,
                    cf(ns_string!("MyLink connected keyboard and mouse")),
                    &mut id,
                )
            };
            if rc == 0 {
                self.0 = Some(id);
            } else {
                tracing::warn!("Cannot prevent idle sleep: {rc}");
            }
        }
    }
}
impl Drop for IdleGuard {
    fn drop(&mut self) {
        self.update(false);
    }
}
