//! Daemon internals for `libexec/owo-roomd`.

pub mod config_watch;
pub mod control;
pub mod control_rpc;
pub mod ctl_client;
pub mod ctl_manifest;
pub mod daemon;
pub mod mux_sync;
pub mod parity;
pub mod policy;
pub mod room_state;
pub mod service;
pub mod speak_watcher;
pub mod web_spa;
