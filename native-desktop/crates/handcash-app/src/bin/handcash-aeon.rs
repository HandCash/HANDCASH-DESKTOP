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

fn log_dirs() -> Vec<std::path::PathBuf> {
    let mut dirs = Vec::with_capacity(2);
    if cfg!(target_os = "linux") {
        if let Some(base) = std::env::var_os("XDG_STATE_HOME")
            .map(std::path::PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".local/state"))
            })
        {
            dirs.push(base.join("handcash"));
        }
    } else {
        dirs.push(handcash_shell::paths::user_data_dir().join("logs"));
    }
    dirs.push(std::env::temp_dir().join("handcash-logs"));
    dirs
}

fn unix_secs_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn write_log_line(filename: &str, append: bool, line: &str) {
    for dir in log_dirs() {
        if std::fs::create_dir_all(&dir).is_err() {
            continue;
        }
        let mut opts = std::fs::OpenOptions::new();
        opts.create(true).write(true);
        if append {
            opts.append(true);
        } else {
            opts.truncate(true);
        }
        if let Ok(mut file) = opts.open(dir.join(filename)) {
            let _ = writeln!(file, "{line}");
            let _ = file.flush();
            return;
        }
    }
}

fn startup_log(msg: &str) {
    eprintln!("[startup] {msg}");
    let line = format!("[{}] {msg}", unix_secs_now());
    write_log_line("handcash-aeon-startup.log", true, &line);
}

fn install_crash_log() {
    let wgpu_backend = std::env::var("WGPU_BACKEND").unwrap_or_default();
    let aeon_gpu_mode = std::env::var("AEON_GPU_MODE").unwrap_or_default();
    let header = format!(
        "[{}] boot version={} os={} arch={} wgpu_backend={wgpu_backend:?} aeon_gpu_mode={aeon_gpu_mode:?}",
        unix_secs_now(),
        handcash_app::APP_VERSION,
        std::env::consts::OS,
        std::env::consts::ARCH,
    );
    // Truncate once per launch so the breadcrumb file stays small and reflects the latest run.
    write_log_line("handcash-aeon-startup.log", false, &header);

    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread_name = std::thread::current()
            .name()
            .unwrap_or("unnamed")
            .to_string();
        let entry = format!(
            "[{}] PANIC version={} os={} arch={} thread={thread_name}\n{info}\n{}\n",
            unix_secs_now(),
            handcash_app::APP_VERSION,
            std::env::consts::OS,
            std::env::consts::ARCH,
            std::backtrace::Backtrace::force_capture(),
        );
        write_log_line("handcash-aeon-crash.log", true, &entry);
        write_log_line(
            "handcash-aeon-startup.log",
            true,
            &format!("[{}] PANIC thread={thread_name}: {info}", unix_secs_now()),
        );
        default_hook(info);
    }));
}

fn acquire_instance_lock() -> handcash_shell::durable::InstanceLock {
    let is_relaunch = std::env::var_os("HANDCASH_RELAUNCH").is_some();
    let res = if is_relaunch {
        handcash_shell::durable::InstanceLock::acquire_default_with_wait(
            std::time::Duration::from_secs(5),
        )
    } else {
        handcash_shell::durable::InstanceLock::acquire_default()
    };
    match res {
        Ok(lock) => {
            startup_log("instance lock acquired");
            lock
        }
        Err(err) => {
            let msg = format!("instance lock failed: {err}");
            startup_log(&msg);
            write_log_line(
                "handcash-aeon-crash.log",
                true,
                &format!("[{}] FATAL {msg}", unix_secs_now()),
            );
            std::process::exit(1);
        }
    }
}

fn main() {
    install_crash_log();
    let instance_lock = acquire_instance_lock();
    handcash_app::theme::register_bundled_fonts();
    startup_log("fonts registered");
    aeon_native::set_clipboard_provider(std::sync::Arc::new(
        handcash_app::platform::PlatformClipboardProvider,
    ));
    startup_log("clipboard provider registered");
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
                startup_log(&format!(
                    "phase {step}/{total}: {label} ({}ms)",
                    t0.elapsed().as_millis()
                ));
                let _ = tx.send(StartupPhase::Loading { label, step, total });
            });
            match res {
                Ok(services) => {
                    services.start_bridge();
                    startup_log(&format!("ready ({}ms)", t0.elapsed().as_millis()));
                    let _ = tx.send(StartupPhase::Ready(services));
                }
                Err(err) => {
                    let msg = format!("failed ({}ms): {err}", t0.elapsed().as_millis());
                    startup_log(&msg);
                    write_log_line(
                        "handcash-aeon-crash.log",
                        true,
                        &format!("[{}] FATAL bootstrap {msg}", unix_secs_now()),
                    );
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

    startup_log("entering aeon_native::run_virtual_dom");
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
    startup_log("exited aeon_native::run_virtual_dom");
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
