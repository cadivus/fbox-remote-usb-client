//! Attaches a USB device to the host vhci_hcd device via a privileged helper.
#![allow(dead_code)]

pub mod attach;
#[cfg(any(test, feature = "linux"))]
pub mod linux_backend;
pub mod pkce;
pub mod vhci;

pub use attach::{AttacherError, Device, DeviceAttacher};
#[cfg(any(test, feature = "linux"))]
pub use linux_backend::linux::VhciAttacher;
pub use pkce::Pkce;
pub use vhci::AttachLine;
