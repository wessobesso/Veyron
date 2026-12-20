//! Service-communication adapters for Veyron.
//!
//! DynamicGPU is an independent project. This crate defines Veyron's client
//! side of that optional integration and currently ships only an absent
//! adapter. No DynamicGPU transport, command set, or source code is included.

mod absent;

pub use absent::AbsentDynamicGpu;
