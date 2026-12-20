//! Service-communication adapters for Veyron.
//!
//! DynamicGPU is an independent project. This crate runs it as a separate
//! program and reads JSON from it. The contract is described in
//! docs/DYNAMICGPU_INTEGRATION.md. No DynamicGPU source code is included.

mod dynamicgpu;

pub use dynamicgpu::DynamicGpuProgram;
