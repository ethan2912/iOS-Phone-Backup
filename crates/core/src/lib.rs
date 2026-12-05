//! Core of ibackup: back up an iPhone to a PC over USB, with no cloud and no iPhone app.
//!
//! The command-line tool and the desktop app both call into this crate. It never prints;
//! progress is reported through callbacks so each front end can show it its own way.
//!
//! It talks to the phone through Apple's own USB service (installed with the Apple Devices
//! app on Windows, or `usbmuxd` on Linux) via the open-source `idevice` crate. Nothing is
//! sent over the network.

pub mod backup;
pub mod categories;
pub mod device;
pub mod photos;

pub use device::{Device, DeviceSummary};

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

/// A flag a front end can set to ask a running job to stop at the next safe point.
#[derive(Clone, Default, Debug)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// Formats a byte count for people, e.g. `1.25 GB`.
pub fn human_bytes(bytes: u64) -> String {
    let gb = bytes as f64 / (1u64 << 30) as f64;
    if gb >= 1.0 {
        format!("{gb:.2} GB")
    } else {
        format!("{:.1} MB", bytes as f64 / (1u64 << 20) as f64)
    }
}
