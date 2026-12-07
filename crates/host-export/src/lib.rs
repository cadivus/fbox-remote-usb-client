//! Attaches a USB device to the host vhci_hcd device via a privileged helper.
#![allow(dead_code)]

pub mod attach;
pub mod pkce;
pub mod vhci;

pub use attach::{AttacherError, Device, DeviceAttacher};
pub use pkce::Pkce;
pub use vhci::AttachLine;
