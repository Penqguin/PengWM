pub mod adapter;
pub mod adapter_macos;
#[cfg(test)]
mod adapter_test;
pub mod child_reaper;
pub mod config;
pub mod event_loop;
pub mod ipc_server;
pub mod key_dispatch;
pub mod launchd;
pub mod location;
pub mod macos;
mod socket_guard;
pub mod startup;
pub mod state;
pub mod ui;
pub mod update_check;
