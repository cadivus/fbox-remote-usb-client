//! Host-side USB/IP server, bridge, and remote-device request backend.
#![allow(dead_code)]

pub mod bridge;
pub mod server;
pub mod wire;

pub use bridge::UrbBridge;
pub use server::{
    BackendError, ExportedDevice, ServerError, UrbBackend, UrbCompletion, UrbRequest, UsbIpServer,
};
pub use wire::{
    cmd, direction, oc, HeaderBasic, OpCommon, RetSubmit, RetUnlink, SubmitCmd, UnlinkCmd,
    UsbDevice, UsbInterface, USBIP_VERSION,
};
