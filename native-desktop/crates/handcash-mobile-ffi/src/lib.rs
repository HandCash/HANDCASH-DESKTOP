// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Headless Rust mobile FFI runtime bridging Capacitor (Android JNI `cdylib` +
//! iOS Swift `staticlib`) to `handcash-storage`, `handcash-engine`, and `handcash-shell`
//! without pulling any UI/renderer crates (`dioxus`, `aeon-native`, `vello`, `wgpu`).

pub mod c_abi;
pub mod runtime;

#[cfg(target_os = "android")]
pub mod android_jni;

pub use runtime::{EventSink, MobileConfig, MobileRuntime};
