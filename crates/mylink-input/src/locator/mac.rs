//! Non-activating AppKit panel. All AppKit mutations live on the main queue.
use super::*;
use dispatch2::{DispatchQueue, DispatchTime};
use objc2::{rc::Retained, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSBackingStoreType, NSColor, NSEvent, NSPanel, NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_foundation::{NSPoint, NSRect, NSSize};
use objc2_quartz_core::{CALayer, CATransaction};
use std::cell::RefCell;

struct Overlay {
    window: Retained<NSPanel>,
    circles: Vec<Retained<CALayer>>,
    trail: Trail,
}
thread_local! {
    static ACTIVE: RefCell<Option<Overlay>> = const {RefCell::new(None)};
}
const HALF: f64 = 180.;
fn mouse() -> Point {
    let p = NSEvent::mouseLocation();
    Point::new(p.x, p.y)
}

pub(super) fn show(id: usize) {
    DispatchQueue::main().exec_async(move || {
        if id != GENERATION.load(Ordering::Relaxed) {
            return;
        }
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let window = NSPanel::initWithContentRect_styleMask_backing_defer(
            NSPanel::alloc(mtm),
            NSRect::new(NSPoint::new(0., 0.), NSSize::new(2. * HALF, 2. * HALF)),
            NSWindowStyleMask::NonactivatingPanel,
            NSBackingStoreType::Buffered,
            false,
        );
        unsafe {
            window.setReleasedWhenClosed(false);
        }
        window.setOpaque(false);
        window.setBackgroundColor(Some(&NSColor::clearColor()));
        window.setHasShadow(false);
        window.setIgnoresMouseEvents(true);
        window.setHidesOnDeactivate(false);
        window.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::IgnoresCycle,
        );
        window.setLevel(101);
        let Some(view) = window.contentView() else {
            return;
        };
        view.setWantsLayer(true);
        let Some(root) = view.layer() else { return };
        let mut circles = Vec::new();
        for i in 0..DOTS + 2 {
            let layer = CALayer::layer();
            let color = if i == DOTS + 1 {
                NSColor::whiteColor()
            } else {
                NSColor::colorWithSRGBRed_green_blue_alpha(0.02, 0.82, 0.75, 1.)
            };
            if i < DOTS {
                layer.setBackgroundColor(Some(&color.CGColor()));
            } else {
                layer.setBorderColor(Some(&color.CGColor()));
                layer.setBorderWidth(if i == DOTS { 3.5 } else { 2. });
                layer.setShadowOpacity(0.8);
                layer.setShadowRadius(2.);
            }
            root.addSublayer(&layer);
            circles.push(layer);
        }
        ACTIVE.with(|slot| {
            if let Some(old) = slot.replace(Some(Overlay {
                window,
                circles,
                trail: Trail::new(id, mouse()),
            })) {
                old.window.orderOut(None);
            }
        });
        tick(id);
    });
}
fn tick(id: usize) {
    ACTIVE.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some(Overlay {
            window,
            circles,
            trail,
        }) = slot.as_mut()
        else {
            return;
        };
        if trail.id != id {
            return;
        }
        let p = mouse();
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        let active = trail.step(p, |i, d, r, a| {
            let layer = &circles[i];
            layer.setFrame(NSRect::new(
                NSPoint::new(HALF + d.x - r, HALF + d.y - r),
                NSSize::new(2. * r, 2. * r),
            ));
            layer.setCornerRadius(r);
            layer.setOpacity(a as f32);
        });
        CATransaction::commit();
        if active {
            window.setFrameOrigin(NSPoint::new(p.x - HALF, p.y - HALF));
            if !window.isVisible() {
                window.orderFrontRegardless();
            }
            if DispatchQueue::main()
                .after(DispatchTime::try_from(FRAME).unwrap(), move || tick(id))
                .is_ok()
            {
                return;
            }
        }
        window.orderOut(None);
        *slot = None;
    });
}
