//! Owlry — Wayland application launcher.
//!
//! Single-crate layout (v2): the daemon, IPC layer, providers, and GTK4 UI
//! all live here. The binary entry point in `main.rs` selects between UI
//! launch (default) and daemon mode (`-d` / `--daemon`).

#[cfg(feature = "gtk-ui")]
pub mod app;
pub mod application_watcher;
pub mod backend;
#[cfg(feature = "bench-exit")]
pub mod bench;
pub mod cli;
pub mod client;
pub mod command_line;
pub mod commands;
pub mod config;
pub mod data;
pub mod filter;
pub mod ipc;
pub mod ipc_auth;
pub mod launch;
#[cfg(feature = "lua")]
pub mod lua;
pub mod notify;
pub mod paths;
pub mod providers;
pub mod scope;
pub mod server;
pub mod theme;
pub mod ui;
#[cfg(feature = "owlkit-ui")]
pub mod ui_owlkit;

// mlua and glob are plain dependencies on purpose (see the mlua line in
// Cargo.toml); without the `lua` feature nothing else names them.
#[cfg(not(feature = "lua"))]
use glob as _;
#[cfg(not(feature = "lua"))]
use mlua as _;
