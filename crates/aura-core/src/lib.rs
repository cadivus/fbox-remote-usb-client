//! Connection and device state machines, with coordinated reconnection.
#![allow(dead_code)]

pub mod recovery;

pub use recovery::{
    BoxMachine, BoxOracle, BoxState, Coordinator, Device, DeviceState, RecoveryOutcome,
};
