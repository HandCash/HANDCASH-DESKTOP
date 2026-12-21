// Copyright HandCash. Licensed under the Apache License, Version 2.0.
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let version_path = manifest_dir.join("../VERSION");
    println!("cargo:rerun-if-changed={}", version_path.display());
    println!("cargo:rerun-if-env-changed=HANDCASH_APP_VERSION");

    let version = env::var("HANDCASH_APP_VERSION")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| fs::read_to_string(&version_path).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()))
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string());

    emit_target_metadata(&version);
}

fn emit_target_metadata(version: &str) {
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_else(|_| "unknown".into());
    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_else(|_| "unknown".into());
    let target_triple = env::var("TARGET").unwrap_or_else(|_| format!("{target_arch}-{target_os}"));
    println!("cargo:rustc-env=HANDCASH_PACKAGE_VERSION={version}");
    println!("cargo:rustc-env=HANDCASH_TARGET_OS={target_os}");
    println!("cargo:rustc-env=HANDCASH_TARGET_ARCH={target_arch}");
    println!("cargo:rustc-env=HANDCASH_TARGET_TRIPLE={target_triple}");
}


#[allow(dead_code)]
fn _assert_path_exists(_p: &Path) {}
