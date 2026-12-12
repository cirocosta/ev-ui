//! Frame layers on the headless renderer: draw order, the index list
//! across layers, draw counts, and that a steady frame allocates nothing.

use std::sync::Arc;

use ev_draw::arena::{Arena, HeapBlocks};
use ev_draw::atlas::Atlas;
use ev_draw::chunk::{Chunk, ChunkBuilder};
use ev_draw::color::{Palette, Rgba};
use ev_draw::frame::{Frame, LayerId, Slot, SlotId};
use ev_draw::geom::{Point, Rect, Scale, Size};
use ev_draw::instance::Instance;
use ev_draw::render::{NullRenderer, Renderer};
use ev_gauge::alloc::{Counting, thread_counts};

#[global_allocator]
static ALLOC: Counting = Counting;

const RED: Rgba = Rgba::new(255, 0, 0, 255);
const GREEN: Rgba = Rgba::new(0, 255, 0, 255);
const BLUE: Rgba = Rgba::new(0, 0, 255, 255);
const BLACK: Rgba = Rgba::new(0, 0, 0, 255);
const YELLOW: Rgba = Rgba::new(255, 255, 0, 255);
const CYAN: Rgba = Rgba::new(0, 255, 255, 255);
const MAGENTA: Rgba = Rgba::new(255, 0, 255, 255);
const GRAY: Rgba = Rgba::new(128, 128, 128, 255);

struct World {
    arena: Arena,
    renderer: NullRenderer,
    frame: Frame,
}

fn world() -> World {
    let heap = Arc::new(HeapBlocks::new());
    let arena = Arena::new(heap.clone(), 1 << 12);
    let renderer = NullRenderer::new(arena.clone(), heap, Atlas::new(64));
    World {
        arena,
        renderer,
        frame: Frame::new(),
    }
}

impl World {
    fn begin(&mut self) -> SlotId {
        self.frame.begin(
            Size::new(100.0, 60.0),
            Scale(1.0),
            Rgba::new(255, 255, 255, 255),
        );
        self.frame
            .slot(Slot::new(Point::default(), Rect::default(), 1.0))
    }

    fn render(&mut self) -> ev_draw::render::RenderStats {
        self.renderer.render(&self.frame, &Palette::default())
    }

    /// The fill colors of the last frame's draw list, in draw order.
    fn order(&self) -> Vec<Rgba> {
        self.renderer
            .resolved()
            .map(|(instance, _)| match instance.fill_paint() {
                ev_draw::color::Paint::Literal(c) => c,
                ev_draw::color::Paint::Indexed { .. } => panic!("literal colors only"),
            })
            .collect()
    }
}

fn quad(color: Rgba) -> Instance {
    Instance::quad(Rect::new(0.0, 0.0, 10.0, 10.0), color.into())
}

/// A chunk with a back and a fore quad.
fn chunk(arena: &Arena, back: Rgba, fore: Rgba) -> Chunk {
    let mut builder = ChunkBuilder::new();
    builder.back(quad(back));
    builder.fore(quad(fore));
    builder.finish(Size::new(10.0, 10.0), arena)
}

/// The scene of the Metal test too: three overlapping layers, each with
/// all four segments (the last with two).
fn three_layers(w: &mut World, chunks: &[Chunk; 3]) {
    let slot = w.begin();
    w.frame.draw(&chunks[0], slot);
    w.frame.mid(quad(GREEN), slot);
    w.frame.over(quad(BLACK), slot);
    assert_eq!(w.frame.layer(), LayerId(1));
    w.frame.draw(&chunks[1], slot);
    w.frame.mid(quad(CYAN), slot);
    assert_eq!(w.frame.layer(), LayerId(2));
    w.frame.draw(&chunks[2], slot);
    w.frame.over(quad(GRAY), slot);
}

fn three_chunks(arena: &Arena) -> [Chunk; 3] {
    [
        chunk(arena, RED, BLUE),
        chunk(arena, YELLOW, MAGENTA),
        chunk(arena, GRAY, GREEN),
    ]
}

#[test]
fn a_new_frame_has_one_layer_and_layer_adds_above() {
    let mut w = world();
    w.begin();
    assert_eq!(w.frame.current_layer(), LayerId(0));
    assert_eq!(w.frame.layers().len(), 1);
    w.frame.layer();
    w.frame.layer();
    assert_eq!(w.frame.current_layer(), LayerId(2));
    assert_eq!(w.frame.layers().len(), 3);
    // begin starts over at layer 0
    w.begin();
    assert_eq!(w.frame.current_layer(), LayerId(0));
    assert_eq!(w.frame.layers().len(), 1);
}

#[test]
fn layers_draw_bottom_first_each_back_mid_fore_over() {
    let mut w = world();
    let chunks = three_chunks(&w.arena);
    three_layers(&mut w, &chunks);
    w.render();
    assert_eq!(
        w.order(),
        vec![
            // layer 0
            RED, GREEN, BLUE, BLACK, // layer 1
            YELLOW, CYAN, MAGENTA, // layer 2
            GRAY, GREEN, GRAY,
        ]
    );
}

#[test]
fn the_layer_accessor_yields_each_layers_own_lists() {
    let mut w = world();
    let chunks = three_chunks(&w.arena);
    three_layers(&mut w, &chunks);
    let counts: Vec<[usize; 4]> = w
        .frame
        .layers()
        .map(|l| [l.back.len(), l.mid.len(), l.fore.len(), l.over.len()])
        .collect();
    assert_eq!(counts, vec![[1, 1, 1, 1], [1, 1, 1, 0], [1, 0, 1, 1]]);
    // the flat accessors are the layers one after another
    assert_eq!(w.frame.back().len(), 3);
    assert_eq!(w.frame.fore().len(), 3);
    assert_eq!(w.frame.mid_instances().len(), 2);
    assert_eq!(w.frame.over_instances().len(), 2);
}

#[test]
fn draw_calls_count_the_non_empty_segments_of_each_layer() {
    let mut w = world();
    let chunks = three_chunks(&w.arena);
    three_layers(&mut w, &chunks);
    let stats = w.render();
    // 4 + 3 + 3 segments, each in one arena block
    assert_eq!(stats.draw_calls, 10);
    assert_eq!(stats.instances, 10);

    // an empty layer in the middle adds nothing
    let slot = w.begin();
    w.frame.draw(&chunks[0], slot);
    w.frame.layer();
    w.frame.layer();
    w.frame.draw(&chunks[1], slot);
    let stats = w.render();
    assert_eq!(stats.draw_calls, 4);
    assert_eq!(w.order(), vec![RED, BLUE, YELLOW, MAGENTA]);
}

#[test]
fn only_slot_changes_reuse_the_index_list() {
    let mut w = world();
    let chunks = three_chunks(&w.arena);
    three_layers(&mut w, &chunks);
    assert!(!w.render().index_list_reused);
    three_layers(&mut w, &chunks);
    w.frame.slot_mut(SlotId(0)).offset = [7.0, 3.0];
    let stats = w.render();
    assert!(stats.index_list_reused);
    // only the four transients were written
    assert_eq!(stats.index_bytes, 4 * 8);
}

#[test]
fn moving_a_span_to_another_layer_rewrites_the_list() {
    let mut w = world();
    let chunks = three_chunks(&w.arena);
    // the same flat span lists, the layer boundary in two places
    let slot = w.begin();
    w.frame.draw(&chunks[0], slot);
    w.frame.draw(&chunks[1], slot);
    w.frame.layer();
    w.frame.draw(&chunks[2], slot);
    assert!(!w.render().index_list_reused);
    let first = w.order();

    let slot = w.begin();
    w.frame.draw(&chunks[0], slot);
    w.frame.layer();
    w.frame.draw(&chunks[1], slot);
    w.frame.draw(&chunks[2], slot);
    let stats = w.render();
    assert!(!stats.index_list_reused, "the layers differ");
    // and the draw order really is another one
    assert_ne!(w.order(), first);
    assert_eq!(
        w.order(),
        vec![RED, BLUE, YELLOW, GRAY, MAGENTA, GREEN],
        "layer 1 now holds both chunks' back then fore"
    );
    assert_eq!(first, vec![RED, YELLOW, BLUE, MAGENTA, GRAY, GREEN]);
}

#[test]
fn an_empty_layer_is_part_of_the_boundaries() {
    let mut w = world();
    let chunks = three_chunks(&w.arena);
    let slot = w.begin();
    w.frame.draw(&chunks[0], slot);
    assert!(!w.render().index_list_reused);
    let slot = w.begin();
    w.frame.draw(&chunks[0], slot);
    assert!(w.render().index_list_reused);
    // a trailing empty layer is another layout, though it draws the same
    let slot = w.begin();
    w.frame.draw(&chunks[0], slot);
    w.frame.layer();
    assert!(!w.render().index_list_reused);
    assert_eq!(w.order(), vec![RED, BLUE]);
}

#[test]
fn a_slot_may_be_used_from_any_layer() {
    let mut w = world();
    let chunks = three_chunks(&w.arena);
    let first = w.begin();
    let second = w
        .frame
        .slot(Slot::new(Point::new(5.0, 5.0), Rect::default(), 0.5));
    w.frame.draw(&chunks[0], second);
    w.frame.layer();
    w.frame.draw(&chunks[1], first);
    w.frame.layer();
    w.frame.draw(&chunks[2], second);
    w.render();
    let slots: Vec<f32> = w
        .renderer
        .resolved()
        .map(|(_, slot)| slot.opacity)
        .collect();
    assert_eq!(slots, vec![0.5, 0.5, 1.0, 1.0, 0.5, 0.5]);
}

#[test]
fn a_steady_three_layer_frame_allocates_nothing_and_reuses_its_list() {
    let mut w = world();
    let chunks = three_chunks(&w.arena);
    for _ in 0..3 {
        three_layers(&mut w, &chunks);
        w.render();
    }
    let before = thread_counts().0;
    for tick in 0..200u8 {
        three_layers(&mut w, &chunks);
        w.frame.slot_mut(SlotId(0)).offset = [f32::from(tick % 7), 0.0];
        let stats = w.render();
        assert!(stats.index_list_reused);
        assert_eq!(stats.draw_calls, 10);
    }
    assert_eq!(thread_counts().0 - before, 0);
}
