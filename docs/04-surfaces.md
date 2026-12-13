# 4. Make a large list

A short to-do list can use `Ui::scroll` and declare all its rows. A feed
with 50,000 entries should not rebuild 50,000 widgets just to show eight.
Use a `SurfaceView` for a virtual list with variable-height rows.

| If you are building… | Start with… |
| --- | --- |
| A few form fields or a short list | Ordinary widgets and `Ui::scroll` |
| A chat feed, log, or session list | `SurfaceView` over snapshot rows |
| A chart or other custom canvas | `reserve` and `App::paint` |

```mermaid
flowchart LR
    A["App snapshot: rows and revisions"] --> B["Surface height index and anchor"]
    B --> C["Prepare visible and nearby rows"]
    C --> D["Height and retained chunk"]
    D --> E["Paint the viewport"]
```

## Give the surface facts, not a tree of widgets

1. Implement [`RowList`] over a cheap immutable snapshot. Give each `Row`
   a stable ID and change its revision when its prepared content changes.
   Publish the new handle with the actual changes through `set_rows`.
2. Implement [`Prepare`]: turn a row at the requested width into its
   height and draw chunk. Keep it pure over its inputs so the preparation
   pool can run it. Visible misses may prepare inline within a cooperative
   budget; one expensive row can still overrun a frame.
3. Keep a `SurfaceView` in the app. Call `view.declare(ui)` from `build`
   to register the viewport and process scrolling; call `view.paint(cx)`
   from `paint`. The [gallery wiring] and [row renderer] are working
   examples, including how a snapshot update reaches the view.

The surface keeps a height index for the list, not a retained widget per
item. It keeps draw chunks near the viewport. An anchor tracks the row
being read so a new height above it need not move that row under the reader.

## Let progress wake the right window

With `SurfaceView`, a worker-owned visible row wakes the interested window
when its result is ready. If you use a raw `Surface`, prefer `layout_in`
during paint. With separate layout and paint passes, call `request_progress`
on each visible paint after layout or accepted external placement. Don't
poll while all remaining work belongs to a worker.

Check hits against what was actually painted. If a snapshot removed the
row since that paint, a hit can still identify the old row but report it as
no longer present. Treat that as a stale action, not an instruction to
activate whatever now occupies the index.

[`RowList`]: ../crates/ev-ui/src/surface/mod.rs
[`Prepare`]: ../crates/ev-ui/src/surface/mod.rs
[gallery wiring]: ../crates/ev-ui/examples/gallery/app.rs
[row renderer]: ../crates/ev-ui/examples/gallery/rows.rs

[Next: test and measure](05-testing-and-performance.md) · [Home](../README.md)
