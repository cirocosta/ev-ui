//! The recorder and the benchmark drive the same buttons at 60 Hz.
use std::time::Duration;

use ev_ui::host::{Button, Event, Host, Modifiers, Pointer, PointerKind, Script, WindowId};
use ev_ui::{App, Driver, Presenter};

use super::checklist;

pub const TICK: Duration = Duration::from_nanos(16_666_667);
pub const FRAMES: u32 = 270;

pub fn input<A: App, P: Presenter>(
    script: &mut Script<Driver<A, P>>,
    window: WindowId,
    frame: u32,
) -> Result<(), &'static str> {
    for (start, task) in [
        (8, 0),
        (38, 1),
        (62, 2),
        (86, 3),
        (138, 0),
        (163, 1),
        (187, 2),
        (210, 3),
    ] {
        if frame == start {
            pointer(script, window, task, PointerKind::Down)?;
        } else if frame == start + 4 {
            pointer(script, window, task, PointerKind::Up)?;
        }
    }
    Ok(())
}

pub fn pointer<A: App, P: Presenter>(
    script: &mut Script<Driver<A, P>>,
    window: WindowId,
    task: usize,
    kind: PointerKind,
) -> Result<(), &'static str> {
    let rect = script
        .handler()
        .geometry()
        .rect(checklist::button(task))
        .ok_or("missing task")?;
    let center = checklist::checkbox_center(rect);
    let mut pointer = Pointer {
        kind,
        position: (center.x, center.y),
        button: Some(Button::Left),
        clicks: 1,
        modifiers: Modifiers::NONE,
        time: script.host().now(),
    };
    script.send(window, Event::Pointer(pointer));
    if kind == PointerKind::Up {
        pointer.kind = PointerKind::Moved;
        pointer.position = (1., 1.);
        pointer.button = None;
        script.send(window, Event::Pointer(pointer));
    }
    Ok(())
}
