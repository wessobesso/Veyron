//! Virtualization adapters for Veyron.
//!
//! Production discovery uses QEMU/KVM through libvirt. The disconnected
//! adapter remains available as a fallback when the manager must run without
//! a hypervisor connection. This crate is the only place that talks to libvirt.

mod clone;
mod console;
mod console_io;
mod console_session;
mod disconnected;
mod domain_xml;
mod error;
mod firmware;
mod gpu_xml;
// Guest-changing commands stay unused until they have a reviewed workflow.
#[allow(dead_code)]
mod guest_agent;
mod guest_xml;
mod libvirt;
mod network;
mod network_xml;
mod nic_xml;
mod nvme;
mod portability;
mod probe;
mod report;
mod settings_xml;
mod snapshot;
mod snapshot_xml;
mod spice;
mod spice_agent;
mod state;
mod storage;
mod storage_xml;
mod usb;
mod vnc;
mod xml;

pub use console_session::{is_temporary_console_error, ConsoleSession};
pub use disconnected::DisconnectedHypervisor;
pub use firmware::discovered_ovmf_loader;
pub use libvirt::LibvirtHypervisor;
pub use probe::{host_checks as collect_host_checks, viewer_checks as collect_viewer_checks};
