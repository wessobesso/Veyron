//! NVIDIA primary GPUs, through the driver's PRIME render offload.
//!
//! DynamicGPU's launcher sets `__NV_PRIME_RENDER_OFFLOAD=1`,
//! `__GLX_VENDOR_LIBRARY_NAME=nvidia` and `__VK_LAYER_NV_optimus=NVIDIA_only`
//! for the one program, and removes the desktop's limits to the host GPU. The
//! program renders on the NVIDIA GPU and the host GPU shows the result, so the
//! compositor never touches the NVIDIA GPU. Veyron does not set these values
//! itself; it only checks that the driver is ready for them.

use super::{OffloadState, RequiredNode, VendorOffload};
use crate::gpu::device::Vendor;

pub(super) const NVIDIA: VendorOffload = VendorOffload {
    vendor: Vendor::Nvidia,
    state: OffloadState::Verified,
    drivers: &["nvidia"],
    nodes: &[
        RequiredNode {
            label: "the GPU's own NVIDIA device (/dev/nvidiaN)",
            matches: is_gpu_node,
        },
        RequiredNode {
            label: "/dev/nvidiactl",
            matches: is_control_node,
        },
    ],
    note: "DynamicGPU starts programs on NVIDIA GPUs with PRIME render offload, for Vulkan, OpenGL (GLX) and EGL on Wayland. It was verified with an Intel host GPU on one laptop.",
};

fn is_gpu_node(path: &str) -> bool {
    path.strip_prefix("/dev/nvidia")
        .is_some_and(|minor| !minor.is_empty() && minor.bytes().all(|b| b.is_ascii_digit()))
}

fn is_control_node(path: &str) -> bool {
    path == "/dev/nvidiactl"
}
