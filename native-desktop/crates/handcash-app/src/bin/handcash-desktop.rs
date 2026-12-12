// Copyright HandCash. Licensed under the Apache License, Version 2.0.
#![cfg_attr(all(target_os = "windows", not(debug_assertions)), windows_subsystem = "windows")]
//! Cross-platform desktop entrypoint: the shared `HandCashApp` component
//! and service tree rendered by `dioxus/desktop` (WebKitGTK on Linux,
//! WKWebView on macOS, WebView2 on Windows), matching Alignity's shell.

use dioxus::desktop::{Config, LogicalSize, WindowBuilder};
use handcash_app::{AppServices, HandCashBootstrapApp, StartupHandle, StartupPhase};
use std::io::Write;
use std::time::Instant;

#[cfg(any(test, target_os = "linux"))]
fn should_enable_fcitx(module_is_set: bool, modifiers: &str) -> bool {
    !module_is_set && modifiers.split_whitespace().any(|part| part == "@im=fcitx")
}

/// Only disable WebKitGTK's GPU DMA-BUF compositor on Linux when the user has
/// not explicitly configured it and the host either runs the proprietary NVIDIA
/// kernel module or has no DRM render node (headless/VM/software). Mesa GPUs
/// (Intel, AMD, Qualcomm/freedreno, etc.) keep hardware DMA-BUF compositing.
#[cfg(any(test, target_os = "linux"))]
fn should_disable_dmabuf(env_is_set: bool, has_nvidia_module: bool, has_render_node: bool) -> bool {
    !env_is_set && (has_nvidia_module || !has_render_node)
}

#[cfg(target_os = "linux")]
fn host_has_drm_render_node() -> bool {
    std::fs::read_dir("/dev/dri")
        .ok()
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .any(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with("renderD"))
        })
}

fn install_crash_log() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let dir = if cfg!(target_os = "linux") {
            std::env::var_os("XDG_STATE_HOME")
                .map(std::path::PathBuf::from)
                .or_else(|| {
                    std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".local/state"))
                })
                .map(|base| base.join("handcash"))
        } else {
            Some(handcash_shell::paths::user_data_dir().join("logs"))
        };
        if let Some(dir) = dir {
            let _ = std::fs::create_dir_all(&dir);
            if let Ok(mut file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(dir.join("handcash-desktop-crash.log"))
            {
                let _ = writeln!(
                    file,
                    "{info}\n{}",
                    std::backtrace::Backtrace::force_capture()
                );
            }
        }
        default_hook(info);
    }));
}

fn load_window_icon() -> Option<dioxus::desktop::tao::window::Icon> {
    let img = image::load_from_memory(include_bytes!(
        "../../assets/brand/handcash-logo-black-green.png"
    ))
    .ok()?
    .to_rgba8();
    let (width, height) = img.dimensions();
    dioxus::desktop::tao::window::Icon::from_rgba(img.into_raw(), width, height).ok()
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
    #[cfg(target_os = "linux")]
    {
        // Configure WebKitGTK environment before initializing GTK/WebKit or spawning threads.
        // Keep GPU DMA-BUF compositing enabled on Mesa/DRM GPUs; only fall back to SHM
        // on proprietary NVIDIA modules or headless/software hosts without a render node.
        if should_disable_dmabuf(
            std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_some(),
            std::path::Path::new("/sys/module/nvidia").exists(),
            host_has_drm_render_node(),
        ) {
            std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
        }
        // Dioxus uses X11 on Linux; GTK needs an explicit module to accept
        // fcitx commits instead of forcing dictation through clipboard paste.
        if should_enable_fcitx(
            std::env::var_os("GTK_IM_MODULE").is_some(),
            std::env::var("XMODIFIERS").as_deref().unwrap_or(""),
        ) {
            std::env::set_var("GTK_IM_MODULE", "fcitx");
        }
    }

    install_crash_log();
    let instance_lock = acquire_instance_lock();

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

    let mut window = WindowBuilder::new()
        .with_title("HandCash")
        .with_inner_size(LogicalSize::new(1120.0, 760.0));
    #[cfg(target_os = "linux")]
    {
        window = window.with_decorations(false);
    }
    if let Some(icon) = load_window_icon() {
        window = window.with_window_icon(Some(icon));
    }

    dioxus::LaunchBuilder::desktop()
        .with_cfg(
            Config::new()
                .with_menu(None)
                .with_background_color((7, 13, 10, 255))
                .with_custom_head(handcash_app::theme::desktop_custom_head())
                .with_window(window),
        )
        .with_context(StartupHandle { rx })
        .launch(HandCashBootstrapApp);
    drop(instance_lock);
}

#[cfg(test)]
mod tests {
    use super::{should_disable_dmabuf, should_enable_fcitx};

    #[test]
    fn dmabuf_stays_enabled_on_mesa_and_honors_env_override() {
        assert!(!should_disable_dmabuf(false, false, true));
        assert!(should_disable_dmabuf(false, true, true));
        assert!(should_disable_dmabuf(false, false, false));
        assert!(!should_disable_dmabuf(true, true, false));
    }

    #[test]
    fn fcitx_requires_session_opt_in_and_preserves_module_override() {
        assert!(should_enable_fcitx(false, "@im=fcitx"));
        assert!(!should_enable_fcitx(true, "@im=fcitx"));
        assert!(!should_enable_fcitx(false, ""));
        assert!(!should_enable_fcitx(false, "@im=ibus"));
        assert!(!should_enable_fcitx(false, "@im=fcitx-other"));
    }

    #[test]
    fn engine_block_on_succeeds_inside_tokio_runtime() {
        let dir = std::env::temp_dir().join(format!(
            "hc-desktop-rt-test-{}-std",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let services = handcash_app::AppServices::open_in(dir.clone(), true).expect("open services");
        let outer = tokio::runtime::Runtime::new().expect("outer tokio runtime");
        let (val, snap) = outer.block_on(async {
            let v = services.engine.block_on(async { 42usize });
            (v, services.read_snapshot())
        });
        assert_eq!(val, 42);
        assert_eq!(snap.balance.displayed_sats, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn single_instance_lock_blocks_second_launch_until_drop() {
        let dir = std::env::temp_dir().join(format!("hc-desktop-lock-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let first = handcash_shell::durable::InstanceLock::acquire(&dir).expect("first lock");
        assert!(handcash_shell::durable::InstanceLock::acquire(&dir).is_err());
        drop(first);
        let second = handcash_shell::durable::InstanceLock::acquire(&dir).expect("reacquire");
        drop(second);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
