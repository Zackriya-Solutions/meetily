//! ONNX Runtime session creation. The runtime library is the one the app ships (`ort` is built
//! with `load-dynamic` on Windows, see `crate::ensure_onnx_runtime_available`).

use anyhow::{anyhow, Result};
use ort::session::builder::GraphOptimizationLevel;
use ort::session::Session;
use std::path::Path;

pub fn create_session(path: &Path, threads: usize) -> Result<Session> {
    crate::ensure_onnx_runtime_available()?;
    Session::builder()
        .map_err(|e| anyhow!("ONNX session builder: {e}"))?
        .with_optimization_level(GraphOptimizationLevel::Level3)
        .map_err(|e| anyhow!("ONNX optimization level: {e}"))?
        .with_intra_threads(threads.max(1))
        .map_err(|e| anyhow!("ONNX intra threads: {e}"))?
        .with_inter_threads(1)
        .map_err(|e| anyhow!("ONNX inter threads: {e}"))?
        .commit_from_file(path)
        .map_err(|e| anyhow!("failed to load model {}: {e}", path.display()))
}

/// Number of ONNX threads: half the logical cores, 1..=8.
pub fn default_threads() -> usize {
    std::thread::available_parallelism().map(|n| (n.get() / 2).clamp(1, 8)).unwrap_or(2)
}
