//! Retained OpenGL renderer for Desk's SDL/X11 preview.
#![allow(unsafe_code)]

mod blocks;
mod context;
mod damage;
mod flight;
mod image;
mod sdl;
mod surface;
mod x11_wait;
pub use blocks::RetainedBlocks;

mod draw;
mod glyph_pages;

pub use sdl::{SdlCursor, SdlEvent, SdlSize, SdlStamped, SdlWake, WindowAction};

mod worker;
pub use worker::{
    CaptureTooLarge, DiscardCause, GraphicsConfig, GraphicsWorker, Readback, SubmissionReport,
};
