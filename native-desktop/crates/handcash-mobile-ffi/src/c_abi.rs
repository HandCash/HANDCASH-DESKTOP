// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Panic-safe C-ABI bindings matching `include/handcash_mobile_ffi.h`
//! for iOS `staticlib` (`HandCashMobile.xcframework`) and native C/Swift hosts.

use crate::runtime::{EventSink, MobileConfig, MobileRuntime};
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_void};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr;
use std::sync::Arc;

#[repr(C)]
pub struct HcMobileHandle {
    runtime: Arc<MobileRuntime>,
}

pub type HcMobileEventCb = extern "C" fn(event_json: *const c_char, user_data: *mut c_void);

struct SendCallback {
    cb: HcMobileEventCb,
    user_data: usize,
}

unsafe impl Send for SendCallback {}
unsafe impl Sync for SendCallback {}

fn into_c_string(s: String) -> *mut c_char {
    match CString::new(s) {
        Ok(cs) => cs.into_raw(),
        Err(_) => CString::new("{\"ok\":false,\"error\":\"nul byte in response\"}")
            .expect("static json")
            .into_raw(),
    }
}

unsafe fn read_c_str<'a>(ptr: *const c_char) -> Result<&'a str, String> {
    if ptr.is_null() {
        return Err("null pointer argument".into());
    }
    CStr::from_ptr(ptr)
        .to_str()
        .map_err(|_| "invalid UTF-8 argument".into())
}

#[no_mangle]
pub unsafe extern "C" fn hc_mobile_init(
    config_json: *const c_char,
    event_cb: Option<HcMobileEventCb>,
    user_data: *mut c_void,
    out_err: *mut *mut c_char,
) -> *mut HcMobileHandle {
    if !out_err.is_null() {
        *out_err = ptr::null_mut();
    }
    let res = catch_unwind(AssertUnwindSafe(|| -> Result<*mut HcMobileHandle, String> {
        let raw = read_c_str(config_json)?;
        let cfg: MobileConfig =
            serde_json::from_str(raw).map_err(|e| format!("invalid config JSON: {e}"))?;
        let sink: Option<EventSink> = event_cb.map(|cb| {
            let holder = SendCallback {
                cb,
                user_data: user_data as usize,
            };
            Arc::new(move |val: serde_json::Value| {
                if let Ok(text) = serde_json::to_string(&val) {
                    if let Ok(cs) = CString::new(text) {
                        (holder.cb)(cs.as_ptr(), holder.user_data as *mut c_void);
                    }
                }
            }) as EventSink
        });
        let runtime = MobileRuntime::init(cfg, sink)?;
        Ok(Box::into_raw(Box::new(HcMobileHandle { runtime })))
    }));
    match res {
        Ok(Ok(handle)) => handle,
        Ok(Err(msg)) => {
            if !out_err.is_null() {
                *out_err = into_c_string(msg);
            }
            ptr::null_mut()
        }
        Err(_) => {
            if !out_err.is_null() {
                *out_err = into_c_string("panic in hc_mobile_init".into());
            }
            ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn hc_mobile_invoke(
    handle: *mut HcMobileHandle,
    method: *const c_char,
    params_json: *const c_char,
) -> *mut c_char {
    let res = catch_unwind(AssertUnwindSafe(|| {
        if handle.is_null() {
            return "{\"ok\":false,\"error\":\"null mobile runtime handle\"}".to_string();
        }
        let h = &*handle;
        let method_str = match read_c_str(method) {
            Ok(s) => s,
            Err(e) => return serde_json::json!({ "ok": false, "error": e }).to_string(),
        };
        let params_str = if params_json.is_null() {
            "{}"
        } else {
            match read_c_str(params_json) {
                Ok(s) => s,
                Err(e) => return serde_json::json!({ "ok": false, "error": e }).to_string(),
            }
        };
        h.runtime.invoke_envelope(method_str, params_str)
    }));
    match res {
        Ok(body) => into_c_string(body),
        Err(_) => into_c_string("{\"ok\":false,\"error\":\"panic in hc_mobile_invoke\"}".into()),
    }
}

#[no_mangle]
pub unsafe extern "C" fn hc_mobile_lifecycle(
    handle: *mut HcMobileHandle,
    event_json: *const c_char,
) -> *mut c_char {
    let res = catch_unwind(AssertUnwindSafe(|| {
        if handle.is_null() {
            return "{\"ok\":false,\"error\":\"null mobile runtime handle\"}".to_string();
        }
        let h = &*handle;
        let raw = if event_json.is_null() {
            "{}"
        } else {
            match read_c_str(event_json) {
                Ok(s) => s,
                Err(e) => return serde_json::json!({ "ok": false, "error": e }).to_string(),
            }
        };
        h.runtime.lifecycle_envelope(raw)
    }));
    match res {
        Ok(body) => into_c_string(body),
        Err(_) => into_c_string("{\"ok\":false,\"error\":\"panic in hc_mobile_lifecycle\"}".into()),
    }
}

#[no_mangle]
pub unsafe extern "C" fn hc_mobile_shutdown(handle: *mut HcMobileHandle) {
    if handle.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let boxed = Box::from_raw(handle);
        boxed.runtime.shutdown();
    }));
}

#[no_mangle]
pub unsafe extern "C" fn hc_mobile_free_string(ptr: *mut c_char) {
    if ptr.is_null() {
        return;
    }
    let _ = CString::from_raw(ptr);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn c_abi_init_invoke_lifecycle_and_shutdown_roundtrip() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("hc-mobile-cabi-{nanos}"));
        let cfg = serde_json::json!({
            "userDataDir": root.to_string_lossy(),
            "durableDir": root.join("durable").to_string_lossy(),
            "brc39ArchiveDir": root.join("brc39-archive").to_string_lossy(),
            "testnet": false
        });
        let c_cfg = CString::new(cfg.to_string()).unwrap();
        let mut err_ptr: *mut c_char = ptr::null_mut();

        unsafe {
            let handle = hc_mobile_init(c_cfg.as_ptr(), None, ptr::null_mut(), &mut err_ptr);
            assert!(err_ptr.is_null());
            assert!(!handle.is_null());

            let m = CString::new("runtime.status").unwrap();
            let p = CString::new("{}").unwrap();
            let res_ptr = hc_mobile_invoke(handle, m.as_ptr(), p.as_ptr());
            let res_str = CStr::from_ptr(res_ptr).to_str().unwrap().to_string();
            hc_mobile_free_string(res_ptr);

            let env: serde_json::Value = serde_json::from_str(&res_str).unwrap();
            assert_eq!(env["ok"], true);
            assert_eq!(env["result"]["v"], 1);
            assert_eq!(env["result"]["engine"]["storage"], "sqlite-wal");

            let ev = CString::new("{\"event\":\"online\"}").unwrap();
            let lc_ptr = hc_mobile_lifecycle(handle, ev.as_ptr());
            let lc_str = CStr::from_ptr(lc_ptr).to_str().unwrap().to_string();
            hc_mobile_free_string(lc_ptr);
            let lc_env: serde_json::Value = serde_json::from_str(&lc_str).unwrap();
            assert_eq!(lc_env["ok"], true);
            assert_eq!(lc_env["result"]["gapDetected"], true);

            hc_mobile_shutdown(handle);
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}
