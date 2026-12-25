# Frames, state and input

EV UI combines immediate-style declarations with retained layout and drawing. You describe what a window should contain when it needs a frame; EV UI keeps the geometry that survived from the last frame and avoids repeating work that is still valid.

## The ownership boundary

| Your application | EV UI |
| --- | --- |
| Documents, tasks, settings, model snapshots | Window interaction state, focus, input routing |
| The current widget declarations and stable IDs | Layout and geometry for those declarations |
| Custom content and decisions about changes | Retained draw chunks, text and glyph caches, presentation |

A declaration is not durable application state. Keep the data needed to reconstruct the interface in your application. Keep an ID stable as the value, label or position of a control changes. For a collection that permits reordering or deletion, use a permanent record ID instead of the row's current index. Give children distinct names within their scopes.

## What happens when a button is clicked?

```mermaid
flowchart TD
    G[Previously committed geometry] --> R[Route input]
    R --> B[App build reads widget responses]
    B --> L[Resolve layout]
    L --> P[Paint widgets and custom content]
    P --> F[Paint floating layers]
    F --> S[Submit or reuse drawing]
    S --> G
```

The pointer interacts with the committed geometry, not a hypothetical rectangle that the next declaration might produce. A widget response during `build` therefore describes routed input and prior geometry. To locate custom content in the current frame, obtain its resolved rectangle in `App::paint` instead.

`App::event` handles input that the toolkit did not consume. It occurs after drawing has been prepared. A late change cannot alter that frame: pointer-driven changes in this hook need an explicit request for another frame. The [App trait](../crates/ev-ui/src/driver.rs) defines which events reach each hook and when requests are automatic. `App::pre_input` is for claiming an input before routing, not a normal way to listen to keys. Claiming it can cancel existing gestures.

## Process input in order

Imagine the text input receives `Pack`, Enter, `Walk`, Enter, `Next` before its next build. A handler that only looks at the final string cannot reliably distinguish two submissions and one unfinished draft. The [to-do example](../crates/ev-ui/examples/todo_list.rs) uses `TextFieldHook` to consume Enter exactly in sequence. It does not submit an active input-method composition. Its [scripted test](../crates/ev-ui/tests/ui/todo_list.rs) checks the two committed tasks and the remaining draft.

## Reuse work without losing correctness

Ordinary declarations already benefit from retained layout and paint. For a subtree that seldom changes, `Ui::cached` is an optional stronger reuse mechanism. Its key must include every input that makes the subtree's output change. A cache hit can skip its closure; do not put indispensable business-state changes in that closure. A focus or interaction change can require work even if the application data is unchanged. Consult the [cache contract](../crates/ev-ui/src/ui.rs) rather than assuming a cache key alone controls all invalidation.

## Schedule work only when needed

- If the declaration reflects the change already, let the current frame deliver it.
- For a late mutation or running animation, call `request_frame`; stop requesting when the animation settles.
- For a scheduled update, use `request_frame_at` with a future host time, not a per-widget polling loop.
- For background work, publish the result first, then wake the host. In `App::wake`, return whether the new application state needs a frame. Prepared surface rows and glyphs can request their own progress independently.

A busy worker is not a reason to repaint repeatedly. Keep the UI thread available for input and adopting completed work.

[Next: draw custom content](03-custom-drawing.md)
