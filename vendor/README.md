# Vendored crates

## silero-rs

Copy of [emotechlab/silero-rs](https://github.com/emotechlab/silero-rs) at
commit `26a6460` (MIT, see `silero-rs/LICENSE`): `src/`, `models/` and the
license only. Upstream pins `ort = "=2.0.0-rc.10"`, whose build script breaks
on cargo's build-dir layout from Rust 1.100 (#918). Cargo allows only one
`ort-sys` (`links = "onnxruntime"`) per build, so this copy moves the pin to
the `ort` in `frontend/src-tauri/Cargo.toml` and takes that crate's shared
ONNX Runtime environment in its constructors. The root `Cargo.toml` swaps it
in with `[patch."https://github.com/emotechlab/silero-rs"]`.

Drop this copy once upstream supports the same `ort` release.
