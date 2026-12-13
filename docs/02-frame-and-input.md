# 2. Follow a frame

Think of EV UI as **declare again, retain what still matches**. Your app
owns the task list and other durable state. The driver owns input routing,
focus, layout, retained paint work, and presentation for one window.

```mermaid
flowchart LR
    A["Last committed geometry"] --> B["Route the next input"]
    B --> C["App::build reads widget responses"]
    C --> D["Resolve the new layout"]
    D --> E["Paint widgets, app content, then floats"]
    E --> F["Submit or reuse the scene"]
    F --> A
```

The pointer hits a rectangle from the committed geometry, not the
rectangle you are about to declare. During `build`, widget responses can
report those events and their previous geometry. During `paint`, you can
read this frame's resolved geometry. An unconsumed event handled by
`App::event` arrives after the build/paint path, so don't expect a state
change there to appear in the already-built scene.

## Keep identity independent of layout

- Name controls with stable `Id`s. Use child scopes for repeated groups.
  Keep a record ID across rename, insert, reorder, and deletion.
- The [to-do list] uses an array index only because tasks are **append-only**.
  If you add sorting or deletion, store a permanent ID on each task first.
- Size by intent: a fixed row height, a growing list, and a column with a gap.
  Use the [style primitives] before computing pixel rectangles yourself.

The driver can reuse layout and paint work without reusing your business
state. `Ui::cached` is an opt-in for a rarely changing subtree: include
everything that should invalidate it in its key. Do not put a state change
in the closure that must execute every frame.

## Consume input where ordering matters

One frame can contain `Pack → Enter → Walk → Enter → Next`. Reading only
the final draft after the batch is not equivalent to handling two submits.
The to-do app uses `TextFieldHook` at each Enter, adding two tasks and
leaving `Next` in the field. It ignores modified Enter and does not submit
an active composition. The [scripted test] queues those events before the
frame and checks both the resulting rows and the remaining draft.

For ordinary global shortcuts, start with unconsumed input. Use
`App::pre_input` only when the app must claim the event before toolkit
routing; claiming it can also cancel toolkit gestures. Read the
[App contract] before owning pointer capture or marked text yourself.

## Request work when it exists

| Situation | What to do |
| --- | --- |
| A declaration already reflects the change | Let the current frame show it. |
| State changed too late for this frame, or animation is still moving | Request one more frame. Stop when settled. |
| Work is due at a future time | Use `request_frame_at` rather than polling on every refresh. |
| A worker has a new snapshot | Publish it first, then call the host waker. In `App::wake`, return true only if app state needs a frame. |

Toolkit rows and glyphs can wake a window independently of `App::wake`.
Don't create a redraw loop merely to wait for those workers.

[to-do list]: ../crates/ev-ui/examples/todo_list.rs
[style primitives]: ../crates/ev-ui/src/style.rs
[scripted test]: ../crates/ev-ui/tests/ui/todo_list.rs
[App contract]: ../crates/ev-ui/src/driver.rs

[Next: paint your own content](03-custom-drawing.md) · [Home](../README.md)
