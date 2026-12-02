// Copyright HandCash. Licensed under the Apache License, Version 2.0.
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let pkg_path = manifest_dir.join("../package.json");
    println!("cargo:rerun-if-changed={}", pkg_path.display());
    println!("cargo:rerun-if-env-changed=HANDCASH_APP_VERSION");

    let version = env::var("HANDCASH_APP_VERSION")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| fs::read_to_string(&pkg_path).ok().and_then(|raw| extract_version(&raw)))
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

fn extract_version(raw: &str) -> Option<String> {
    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("\"version\"") {
            let after_colon = rest.trim_start().strip_prefix(':')?.trim();
            let quoted = after_colon.trim_end_matches(',').trim();
            if quoted.starts_with('"') && quoted.ends_with('"') && quoted.len() >= 2 {
                return Some(quoted[1..quoted.len() - 1].to_string());
            }
        }
    }
    None
}

#[allow(dead_code)]
fn _assert_path_exists(_p: &Path) {}
