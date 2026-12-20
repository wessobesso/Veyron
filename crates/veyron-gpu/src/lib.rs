//! Host GPU management adapters for Veyron.
//!
//! Permanent passthrough planning will live here. Runtime driver rebinding is
//! out of scope for this crate and remains DynamicGPU's responsibility when
//! that optional integration is used. Phase 1 does not inspect or bind GPUs.

mod disconnected;

pub use disconnected::DisconnectedGpuManager;
