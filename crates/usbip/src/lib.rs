//! Host-side USB/IP server, bridge, and remote-device request backend.
#![allow(dead_code)]

pub mod bridge;
pub mod wire;

pub use bridge::UrbBridge;
pub use wire::{
    cmd, direction, oc, HeaderBasic, OpCommon, RetSubmit, RetUnlink, SubmitCmd, UnlinkCmd,
    UsbDevice, USBIP_VERSION,
};
