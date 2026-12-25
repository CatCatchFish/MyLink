//! Short-lived, nonactivating input-source indicator. Running AppKit in a
//! separate invocation keeps its main loop off the network and injection paths.
use anyhow::{Context, Result};
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSColor, NSFont, NSPanel,
    NSScreen, NSStatusWindowLevel, NSTextField, NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_foundation::{NSDate, NSPoint, NSRect, NSRunLoop, NSSize, NSString};
use std::{ffi::c_void, time::Duration};
use tokio::sync::mpsc;

#[link(name = "Carbon", kind = "framework")]
extern "C" {
    fn TISCopyCurrentKeyboardInputSource() -> *const c_void;
    fn TISGetInputSourceProperty(source: *const c_void, key: *const c_void) -> *const c_void;
    static kTISPropertyLocalizedName: *const c_void;
}
#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRelease(value: *const c_void);
}

fn current_name() -> Option<String> {
    // SAFETY: TIS returns a retained source. Its localized name is a borrowed
    // CFString (toll-free bridged to NSString), copied before releasing source.
    unsafe {
        let source = TISCopyCurrentKeyboardInputSource();
        if source.is_null() {
            return None;
        }
        let name = TISGetInputSourceProperty(source, kTISPropertyLocalizedName);
        let text = name.cast::<NSString>().as_ref().map(|s| s.to_string());
        CFRelease(source);
        text.filter(|s| !s.is_empty())
    }
}

pub fn show() -> Result<()> {
    let main = MainThreadMarker::new().context("Input indicator needs the main thread")?;
    objc2::rc::autoreleasepool(|_| {
        let app = NSApplication::sharedApplication(main);
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        let screen = NSScreen::mainScreen(main)
            .context("No active display")?
            .visibleFrame();
        let size = NSSize::new(252., 52.);
        let origin = NSPoint::new(
            screen.origin.x + (screen.size.width - size.width) / 2.,
            screen.origin.y + screen.size.height * 0.16,
        );
        let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
            NSPanel::alloc(main),
            NSRect::new(origin, size),
            NSWindowStyleMask::NonactivatingPanel,
            NSBackingStoreType::Buffered,
            false,
        );
        panel.setHidesOnDeactivate(false);
        panel.setIgnoresMouseEvents(true);
        panel.setLevel(NSStatusWindowLevel);
        panel.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary,
        );
        panel.setOpaque(false);
        panel.setBackgroundColor(Some(&NSColor::colorWithWhite_alpha(0.08, 0.89)));
        let label = NSTextField::labelWithString(&NSString::from_str(""), main);
        label.setFont(Some(&NSFont::systemFontOfSize(19.)));
        label.setTextColor(Some(&NSColor::whiteColor()));
        panel
            .contentView()
            .context("No panel content view")?
            .addSubview(&label);
        // Input-method changes may finish asynchronously after the key-up.
        let run_loop = NSRunLoop::currentRunLoop();
        let mut displayed = String::new();
        for delay in [0.16, 0.24, 0.5] {
            if let Some(name) = current_name().filter(|s| s != &displayed) {
                label.setStringValue(&NSString::from_str(&name));
                label.sizeToFit();
                let mut frame = label.frame();
                frame.size.width = frame.size.width.min(size.width - 16.);
                frame.origin = NSPoint::new(
                    (size.width - frame.size.width) / 2.,
                    (size.height - frame.size.height) / 2.,
                );
                label.setFrame(frame);
                panel.orderFrontRegardless();
                panel.displayIfNeeded();
                displayed = name;
            }
            run_loop.runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(delay));
        }
        panel.orderOut(None);
        anyhow::ensure!(!displayed.is_empty(), "No current input source name");
        Ok(())
    })
}

// The bounded channel contains only a signal, never keystrokes or the PIN.
pub fn start() -> mpsc::Sender<()> {
    let (tx, mut rx) = mpsc::channel(1);
    tokio::spawn(async move {
        while rx.recv().await.is_some() {
            tokio::time::sleep(Duration::from_millis(75)).await;
            let Ok(exe) = std::env::current_exe() else {
                break;
            };
            let mut cmd = tokio::process::Command::new(exe);
            cmd.arg("input-indicator").kill_on_drop(true);
            match cmd.status().await {
                Ok(s) if s.success() => {}
                other => tracing::warn!("Input indicator failed: {other:?}"),
            }
        }
    });
    tx
}
