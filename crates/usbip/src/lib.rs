//! Host-side USB/IP server, bridge, and remote-device request backend.
#![allow(dead_code)]

pub mod bridge;
pub mod wire;

pub use bridge::UrbBridge;
pub use wire::{cmd, oc, HeaderBasic, OpCommon, Submit, USBIP_VERSION};
