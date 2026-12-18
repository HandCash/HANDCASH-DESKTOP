// Copyright HandCash. Licensed under the Apache License, Version 2.0.
#![cfg_attr(all(target_os = "windows", not(debug_assertions)), windows_subsystem = "windows")]
//! Cross-platform desktop entrypoint: the shared `HandCashApp` component
//! and service tree rendered by aeon-native (Taffy + Parley + Vello).
//! Scripts explicitly select `--no-default-features --features aeon` for desktop
//! builds (vs `--features mobile` for Android/iOS).

use dioxus::prelude::VirtualDom;
use handcash_app::{AppServices, HandCashBootstrapApp, StartupHandle, StartupPhase};
use std::io::Write;
use std::time::Instant;

fn install_crash_log() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let dir = if cfg!(target_os = "linux") {
            std::env::var_os("XDG_STATE_HOME")
                .map(std::path::PathBuf::from)
                .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".local/state")))
                .map(|base| base.join("handcash"))
        } else {
            Some(handcash_shell::paths::user_data_dir().join("logs"))
        };
        if let Some(dir) = dir {
            let _ = std::fs::create_dir_all(&dir);
            if let Ok(mut file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(dir.join("handcash-aeon-crash.log"))
            {
                let _ = writeln!(file, "{info}\n{}", std::backtrace::Backtrace::force_capture());
            }
        }
        default_hook(info);
    }));
}

fn acquire_instance_lock() -> handcash_shell::durable::InstanceLock {
    match handcash_shell::durable::InstanceLock::acquire_default() {
        Ok(lock) => lock,
        Err(err) => {
            eprintln!("[startup] {err}");
            std::process::exit(1);
        }
    }
}

fn main() {
    install_crash_log();
    let instance_lock = acquire_instance_lock();
    handcash_app::theme::register_bundled_fonts();
    aeon_native::set_clipboard_provider(std::sync::Arc::new(
        handcash_app::platform::PlatformClipboardProvider,
    ));
    let t0 = Instant::now();
    let (tx, rx) = tokio::sync::watch::channel(StartupPhase::Loading {
        label: "Starting HandCash…",
        step: 0,
        total: 3,
    });

    std::thread::Builder::new()
        .name("handcash-bootstrap".into())
        .spawn(move || {
            let res = AppServices::open_default_with_progress(|label, step, total| {
                eprintln!(
                    "[startup] phase {step}/{total}: {label} ({}ms)",
                    t0.elapsed().as_millis()
                );
                let _ = tx.send(StartupPhase::Loading { label, step, total });
            });
            match res {
                Ok(services) => {
                    services.start_bridge();
                    eprintln!("[startup] ready ({}ms)", t0.elapsed().as_millis());
                    let _ = tx.send(StartupPhase::Ready(services));
                }
                Err(err) => {
                    eprintln!("[startup] failed ({}ms): {err}", t0.elapsed().as_millis());
                    let _ = tx.send(StartupPhase::Failed(err));
                }
            }
        })
        .expect("spawn HandCash bootstrap thread");

    let window_icon = aeon_native::AeonWindowIcon::from_png_bytes(include_bytes!(
        "../../assets/brand/handcash-logo-black-green.png"
    ));

    let config = aeon_native::AeonAppConfig {
        title: "HandCash".to_string(),
        app_id: Some("handcash".to_string()),
        icon: window_icon,
        width: 1120.0,
        height: 760.0,
        ..Default::default()
    };

    let use_pure_tree = std::env::args().any(|a| a == "--tree")
        || std::env::var("HANDCASH_AEON_TREE").as_deref() == Ok("1");
    if use_pure_tree {
        aeon_native::run_tree_app(
            handcash_app::native_ui::HandCashTreeApp::from_startup_rx(rx),
            config,
        );
    } else {
        #[cfg(feature = "aeon-servo")]
        {
            let (servo_host, servo_hook) = handcash_app::servo_browser::ServoBrowserHost::create();
            let dom = VirtualDom::new(HandCashBootstrapApp);
            dom.provide_root_context(StartupHandle { rx });
            dom.provide_root_context(servo_host);
            aeon_native::run_virtual_dom_with_gpu_hook(dom, config, servo_hook);
        }
        #[cfg(not(feature = "aeon-servo"))]
        {
            let dom = VirtualDom::new(HandCashBootstrapApp);
            dom.provide_root_context(StartupHandle { rx });
            aeon_native::run_virtual_dom(dom, config);
        }
    }
    drop(instance_lock);
}

#[cfg(test)]
mod tests {
    #[test]
    fn single_instance_lock_blocks_second_launch_until_drop() {
        let dir = std::env::temp_dir().join(format!("hc-aeon-lock-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let first = handcash_shell::durable::InstanceLock::acquire(&dir).expect("first lock");
        assert!(handcash_shell::durable::InstanceLock::acquire(&dir).is_err());
        drop(first);
        let second = handcash_shell::durable::InstanceLock::acquire(&dir).expect("reacquire");
        drop(second);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
