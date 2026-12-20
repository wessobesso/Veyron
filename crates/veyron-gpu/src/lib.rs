//! Host GPU inventory for Veyron.
//!
//! This crate only reads. It never binds or unbinds drivers: permanent
//! passthrough expects the host to be prepared already, and runtime ownership
//! changes remain DynamicGPU's responsibility.

mod sysfs;

pub use sysfs::SysfsGpuManager;
