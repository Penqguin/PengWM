pub mod adapter;
pub mod adapter_macos;
#[cfg(test)]
pub mod adapter_test;
pub mod config;
pub mod event_loop;
pub mod ipc_server;
pub mod key_dispatch;
pub mod launchd;
pub mod location;
pub mod macos;
pub mod socket_guard;
pub mod state;
pub mod ui;
pub mod update_check;
