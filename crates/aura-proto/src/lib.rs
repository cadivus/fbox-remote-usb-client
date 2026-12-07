//! Control-session types: framing, HTTP and UPnP client, and a mock transport.
pub mod digest;
pub mod fbox_restart;
pub mod framing;
pub mod md5;
pub mod mock;
pub mod session;
pub mod upnp;
pub mod upnp_client;
pub const AURA_DATA_PORT: u16 = 2066;
/// Plain UPnP HTTP control port (default on the box); `49443` for HTTPS.
pub const UPNP_PORT: u16 = 49000;
pub const AURA_CONTROL_URI: &str = "/upnp/control/aura";
/// The SOAP action namespace the box expects.
pub const SOAP_NS: &str = "urn:schemas-any-com:service:aura:1";
