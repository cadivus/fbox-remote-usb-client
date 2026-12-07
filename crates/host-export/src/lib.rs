//! Attaches a USB device to the host vhci_hcd device via a privileged helper.
pub mod attach;
pub mod helper_protocol;
pub mod linux_backend;
pub mod vhci;

pub use attach::{AttacherError, Attachment, Device, DeviceAttacher, PrivHelperAttacher};
pub use helper_protocol::{HelperClient, HelperError, HelperOp, HelperRequest, HelperResponse};
pub use linux_backend::DirectVhciAttacher;
pub use vhci::{AttachLine, DetachLine, UsbSpeed};
