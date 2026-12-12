//! `ruelled` library module: Nostos sync engine, Kobo Wi-Fi radio gating,
//! USB mass storage handoff, boot crash-loop guard, in-app updates, and local
//! IPC.

pub mod boot;
pub mod ipc;
pub mod sync;
pub mod update;
pub mod usb;
pub mod wifi;
