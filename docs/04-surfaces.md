# Large lists and surfaces

A viewport might display eight rows from a feed with fifty thousand entries. Declaring a widget for every row would make the cost of an ordinary frame depend on the entire history. Use ordinary widgets for small lists and `SurfaceView` for a large, virtualized list of variable-height rows.

| Content | Interface |
| --- | --- |
| Form or short list | Widgets inside `Ui::scroll` |
| Chat history, logs, long list | `SurfaceView` |
| Chart or canvas | `reserve` and custom `App::paint` |

## The row lifecycle

```mermaid
flowchart TD
    L[Immutable RowList snapshot] --> H[Height index and anchor]
    H --> Q[Prepare visible and nearby rows]
    Q --> C[Prepared height and draw chunk]
    C --> V[Paint viewport]
    V --> H
```

Implement [`RowList`](../crates/ev-ui/src/surface/mod.rs) over a cheap-to-clone immutable snapshot. A row needs a stable ID and a revision that changes when the row's prepared content changes. Publish a new snapshot and its changes via `set_rows`. Do not use indices as identities for mutable lists.

Implement [`Prepare`](../crates/ev-ui/src/surface/mod.rs) to transform a row and preparation inputs into a height and retained drawing. Keep the preparation independent of UI-thread-only mutable state; the pool can run it on a worker. Inline preparation of visible misses is bounded cooperatively, which still allows one expensive row to exceed a budget.

Store a `SurfaceView` in your app, register it in `build` with `view.declare(ui)`, then call `view.paint(cx)` in `paint`. The [gallery app](../crates/ev-ui/examples/gallery/app.rs) and [row renderer](../crates/ev-ui/examples/gallery/rows.rs) give complete wiring for this pattern.

A height index represents the row sequence, not a widget tree per item. Draw chunks are retained near the viewport. If a measured height changes above the viewport, the anchor keeps the reading position tied to an actual row when possible. The index and snapshots are still real memory costs; use the performance examples to see how changes scale.

## Progress and stale hits

`SurfaceView` arranges for completed visible row preparation to wake the right window. For lower-level `Surface` usage, call `layout_in` while painting, or call `request_progress` on every visible paint after separate layout or accepted external placement. Do not continually request frames while waiting for a worker-owned result.

Input can hit an older painted snapshot. A removed row may still be the row identified by the geometry that received the input. If it is no longer present, discard the stale action rather than applying it to the current occupant of its index.

Measure cold opening, warm scrolling, width changes and row changes independently. Their invalidation patterns differ. See [testing and performance](05-testing-and-performance.md).
