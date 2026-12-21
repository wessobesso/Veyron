//! Intel primary GPUs (Arc). Prepared, not implemented.
//!
//! DynamicGPU refuses to start programs on an Intel primary GPU, for the same
//! reason as for AMD: its settings have not been tried on real hardware.

use super::{OffloadState, VendorOffload};
use crate::gpu::device::Vendor;

pub(super) const INTEL: VendorOffload = VendorOffload {
    vendor: Vendor::Intel,
    state: OffloadState::NotImplemented,
    drivers: &["xe", "i915"],
    nodes: &[],
    note: "DynamicGPU does not start programs on Intel primary GPUs yet. It adds a vendor only after its settings have been tried on real hardware.",
};
