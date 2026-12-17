//! `libwlxs-sw-output.so`: an output plugin for winston, the head unit's Wayland compositor,
//! that composites in software into Linux fbdev framebuffers.
//!
//! It replaces `libwlxs-viv-output.so`, which blits with the Vivante GPU, behind the same
//! plugin ABI (`docs/winston-output-abi.md`). Clients with `wl_shm` buffers are shown; GPU
//! (`wl_viv`) buffers are refused. Several outputs may share one framebuffer, each showing its
//! own rectangle of it (see [`config`] for the settings).
//!
//! Layout: [`plugin`] holds the entry points, [`output`] the outputs and their repaint cycle,
//! [`draw`] the per-surface drawing, [`buffer`] the compositor-side images and
//! [`implementation`] the table through which winston calls all of these. The pixel work
//! itself is in the `blit` crate; [`ffi`] declares everything shared with C.

#![no_std]

extern crate alloc;

mod buffer;
mod config;
mod draw;
mod fbdev;
mod ffi;
mod implementation;
mod output;
mod plugin;

// The C heap as the global allocator, and an aborting panic.
use guest_runtime as _;
