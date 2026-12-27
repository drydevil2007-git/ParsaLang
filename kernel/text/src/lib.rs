//! Host-side test harness for the ParsaOS kernel text module.
//!
//! The real module lives at `kernel/text/rtl.rs` and only needs `alloc`,
//! so the kernel can include it once it has a heap. This crate exists so
//! `cargo test` can verify the shaping/bidi logic on the build host.

extern crate alloc;

#[path = "../rtl.rs"]
pub mod rtl;
