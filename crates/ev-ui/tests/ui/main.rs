//! One integration test binary for ev-ui: every module here is a former
//! test file. A test binary links the toolkit, the renderer and the host,
//! so one per file cost disk and most of the link time.
//!
//! Add a test as a new module: one `mod name;` line below, in alphabetical
//! order. Run one module with `cargo test -p ev-ui --all-features --test ui
//! module::`.
//!
//! Stay apart (each installs a global allocator that counts allocations):
//! `grid_no_alloc.rs`, `no_alloc.rs`, `surface_no_alloc.rs` and
//! `text_field_no_alloc.rs`.

// support modules
mod common;
mod grid_support;
mod logical_flow_support;
mod surface_support;

// tests, alphabetical
mod after_build;
mod cached;
mod commands;
mod differential;
mod dump;
mod frame_cause;
mod glyph_readiness;
mod grid_view;
mod guides;
mod identity_scope;
mod image_admission;
mod interaction;
mod intrinsic_width;
mod latency;
mod layers;
mod layout;
mod layout_random;
mod logical_flow;
mod logical_flow_floats;
mod logical_flow_input;
mod logical_flow_suppression;
mod logical_flow_work;
mod logical_surface;
mod menus;
mod paint;
mod paste_image;
mod pointer_events;
mod pointer_focus;
mod pre_input;
mod pre_input_cancel_order;
mod pre_input_magnify;
mod pre_input_ordering;
mod pre_input_ownership;
mod retention;
mod row_focus;
mod scheduling;
mod surface_above;
mod surface_adopt;
mod surface_anchor;
mod surface_bounds;
mod surface_external;
mod surface_fold_pin;
mod surface_folds;
mod surface_hit_current;
mod surface_memory;
mod surface_move_up;
mod surface_reveal_inset;
mod surface_sched;
mod surface_shutdown;
mod surface_view;
mod surface_work;
mod text_field_caret;
mod text_field_edit;
mod text_field_ime;
mod text_field_keys;
mod text_field_masked;
mod text_field_pointer;
mod text_field_random;
mod text_field_restore;
mod text_field_switch;
mod text_field_view;
mod todo_list;
mod toolkit_api;
mod truncate;
mod wheel_history;

mod delayed_scene;
