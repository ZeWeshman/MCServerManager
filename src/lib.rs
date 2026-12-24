//! Native Rust port of the Minecraft Server Manager.
//!
//! `core` is UI-agnostic (process lifecycle, config, properties, mods,
//! playit, companion mod client...) and reports everything back through a
//! plain `mpsc` channel of [`core::CoreEvent`]s. The front-ends - `tui`,
//! `cli`, `net` and (behind the `gui` feature) `gui` - are built on top.
//!
//! The terminal front-ends use Crossterm/Rustyline across Unix and Windows;
//! the core, `net` and `gui` are also cross-platform.

pub mod ansi;
pub mod core;
pub mod net;

pub mod cli;
pub mod tui;

#[cfg(feature = "gui")]
pub mod gui;
