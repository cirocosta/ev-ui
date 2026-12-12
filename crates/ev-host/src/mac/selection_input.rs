//! `AppKit` input for a measurement window, beginning at its content view.

use dispatch2::DispatchQueue;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSEvent, NSEventModifierFlags, NSEventType};
use objc2_foundation::NSPoint;
use objc2_quartz_core::CACurrentMediaTime;

use super::host::{measurement_now, media_time};
use super::window::MacWindow;
use crate::{Time, Window};

/// The left-button event to send to the measurement window.
#[derive(Clone, Copy, Debug)]
pub enum DragEvent {
    Down,
    Move,
    Up,
}

/// The producer and event stamps and the times around the content-view call.
#[derive(Clone, Copy, Debug)]
pub struct PointerReceipt {
    pub sent: Time,
    pub stamp: Time,
    pub entered: Time,
    pub returned: Time,
}

/// Sends events to one window from any thread without moving the real pointer.
#[derive(Clone, Copy, Debug)]
pub struct PointerInjector(isize);

impl PointerInjector {
    /// Targets the host window. Call on the main thread.
    pub fn for_window(window: &mut dyn Window) -> Option<Self> {
        let window = window.as_any().downcast_mut::<MacWindow>()?;
        Some(Self(window.window_number()))
    }

    /// Queues one event at a point measured from the view's top-left corner.
    /// The completion runs on the main thread, with `None` if delivery failed.
    pub fn send(
        self,
        kind: DragEvent,
        point: (f32, f32),
        complete: impl FnOnce(Option<PointerReceipt>) + Send + 'static,
    ) {
        let seconds = CACurrentMediaTime();
        DispatchQueue::main().exec_async(move || complete(self.deliver(kind, point, seconds)));
    }

    fn deliver(self, kind: DragEvent, point: (f32, f32), seconds: f64) -> Option<PointerReceipt> {
        let mtm = MainThreadMarker::new()?;
        let window = NSApplication::sharedApplication(mtm).windowWithWindowNumber(self.0)?;
        let view = super::window::view_for_window(&window)?;
        let location =
            view.convertPoint_toView(NSPoint::new(f64::from(point.0), f64::from(point.1)), None);
        let ty = match kind {
            DragEvent::Down => NSEventType::LeftMouseDown,
            DragEvent::Move => NSEventType::LeftMouseDragged,
            DragEvent::Up => NSEventType::LeftMouseUp,
        };
        let event = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
            ty,
            location,
            NSEventModifierFlags::empty(),
            seconds,
            self.0,
            None,
            0,
            1,
            if matches!(kind, DragEvent::Up) { 0.0 } else { 1.0 },
        )?;
        let entered = measurement_now();
        match kind {
            DragEvent::Down => view.mouseDown(&event),
            DragEvent::Move => view.mouseDragged(&event),
            DragEvent::Up => view.mouseUp(&event),
        }
        let returned = measurement_now();
        Some(PointerReceipt {
            sent: media_time(seconds),
            stamp: media_time(event.timestamp()),
            entered,
            returned,
        })
    }
}
