//! AMD primary GPUs. Prepared, not implemented.
//!
//! DynamicGPU refuses to start programs on an AMD primary GPU: its settings are
//! only added once they have been tried on real hardware. Veyron therefore
//! offers nothing here, and says why.

use super::{OffloadState, VendorOffload};
use crate::gpu::device::Vendor;

pub(super) const AMD: VendorOffload = VendorOffload {
    vendor: Vendor::Amd,
    state: OffloadState::NotImplemented,
    drivers: &["amdgpu"],
    nodes: &[],
    note: "DynamicGPU does not start programs on AMD primary GPUs yet. It adds a vendor only after its settings have been tried on real hardware.",
};
