// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Android JNI bindings for `io.handcash.mobile.HandCashRustPlugin`.
//! Compiled only on `target_os = "android"` inside `libhandcash_mobile.so`.

use crate::runtime::{EventSink, MobileConfig, MobileRuntime};
use handcash_shell::seal::{register_seal_key_provider, SealKeyProvider};
use jni::objects::{GlobalRef, JClass, JObject, JString, JValue};
use jni::sys::jlong;
use jni::{JNIEnv, JavaVM};
use std::sync::Arc;
use zeroize::Zeroizing;

struct AndroidKeystoreSealProvider {
    vm: JavaVM,
    plugin_ref: GlobalRef,
}

impl AndroidKeystoreSealProvider {
    fn fetch_key(&self, create_if_missing: bool) -> Result<Option<Zeroizing<[u8; 32]>>, String> {
        let mut env = self
            .vm
            .attach_current_thread()
            .map_err(|e| format!("JNI attach failed: {e}"))?;
        let val = env
            .call_method(
                self.plugin_ref.as_obj(),
                "getOrCreateVaultSealKey",
                "(Z)[B",
                &[JValue::Bool(if create_if_missing { 1 } else { 0 })],
            )
            .map_err(|e| format!("Android Keystore JNI call failed: {e}"))?;
        let obj = val
            .l()
            .map_err(|e| format!("Android Keystore JNI return error: {e}"))?;
        if obj.is_null() {
            return Ok(None);
        }
        let bytes = env
            .convert_byte_array(jni::objects::JByteArray::from(obj))
            .map_err(|e| format!("Android Keystore byte array read failed: {e}"))?;
        if bytes.len() != 32 {
            return Err("Android Keystore seal key has wrong length".into());
        }
        let mut key = Zeroizing::new([0u8; 32]);
        key.copy_from_slice(&bytes);
        Ok(Some(key))
    }
}

impl SealKeyProvider for AndroidKeystoreSealProvider {
    fn load_existing_key(&self) -> Result<Option<Zeroizing<[u8; 32]>>, String> {
        self.fetch_key(false)
    }

    fn load_or_create_key(&self) -> Result<Zeroizing<[u8; 32]>, String> {
        self.fetch_key(true)?
            .ok_or_else(|| "Android Keystore did not return a vault seal key".to_string())
    }
}

#[no_mangle]
pub extern "system" fn Java_io_handcash_mobile_HandCashRustPlugin_nativeInit<'local>(
    mut env: JNIEnv<'local>,
    plugin_obj: JObject<'local>,
    config_json: JString<'local>,
) -> jlong {
    let raw: String = match env.get_string(&config_json) {
        Ok(s) => s.into(),
        Err(_) => return 0,
    };
    let cfg: MobileConfig = match serde_json::from_str(&raw) {
        Ok(c) => c,
        Err(_) => return 0,
    };
    let vm = match env.get_java_vm() {
        Ok(vm) => vm,
        Err(_) => return 0,
    };
    let plugin_ref = match env.new_global_ref(&plugin_obj) {
        Ok(r) => r,
        Err(_) => return 0,
    };

    // Register Android Keystore non-auth-bound vault seal provider.
    if let Ok(seal_vm) = env.get_java_vm() {
        if let Ok(seal_ref) = env.new_global_ref(&plugin_obj) {
            register_seal_key_provider(Arc::new(AndroidKeystoreSealProvider {
                vm: seal_vm,
                plugin_ref: seal_ref,
            }));
        }
    }

    let sink: EventSink = Arc::new(move |val| {
        if let Ok(text) = serde_json::to_string(&val) {
            if let Ok(mut attach_env) = vm.attach_current_thread() {
                if let Ok(jstr) = attach_env.new_string(&text) {
                    let _ = attach_env.call_method(
                        plugin_ref.as_obj(),
                        "onNativeEvent",
                        "(Ljava/lang/String;)V",
                        &[JValue::Object(&jstr)],
                    );
                }
            }
        }
    });

    match MobileRuntime::init(cfg, Some(sink)) {
        Ok(rt) => Box::into_raw(Box::new(rt)) as jlong,
        Err(_) => 0,
    }
}

#[no_mangle]
pub extern "system" fn Java_io_handcash_mobile_HandCashRustPlugin_nativeInvoke<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    handle: jlong,
    method: JString<'local>,
    params_json: JString<'local>,
) -> JString<'local> {
    let out = if handle == 0 {
        "{\"ok\":false,\"error\":\"null mobile runtime handle\"}".to_string()
    } else {
        let m: String = env.get_string(&method).map(Into::into).unwrap_or_default();
        let p: String = env
            .get_string(&params_json)
            .map(Into::into)
            .unwrap_or_else(|_| "{}".into());
        let rt = unsafe { &*(handle as *const Arc<MobileRuntime>) };
        rt.invoke_envelope(&m, &p)
    };
    env.new_string(out)
        .unwrap_or_else(|_| env.new_string("{\"ok\":false,\"error\":\"jni string failed\"}").unwrap())
}

#[no_mangle]
pub extern "system" fn Java_io_handcash_mobile_HandCashRustPlugin_nativeLifecycle<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    handle: jlong,
    event_json: JString<'local>,
) -> JString<'local> {
    let out = if handle == 0 {
        "{\"ok\":false,\"error\":\"null mobile runtime handle\"}".to_string()
    } else {
        let ev: String = env
            .get_string(&event_json)
            .map(Into::into)
            .unwrap_or_else(|_| "{}".into());
        let rt = unsafe { &*(handle as *const Arc<MobileRuntime>) };
        rt.lifecycle_envelope(&ev)
    };
    env.new_string(out)
        .unwrap_or_else(|_| env.new_string("{\"ok\":false,\"error\":\"jni string failed\"}").unwrap())
}

#[no_mangle]
pub extern "system" fn Java_io_handcash_mobile_HandCashRustPlugin_nativeShutdown(
    _env: JNIEnv<'_>,
    _class: JClass<'_>,
    handle: jlong,
) {
    if handle == 0 {
        return;
    }
    let boxed = unsafe { Box::from_raw(handle as *mut Arc<MobileRuntime>) };
    boxed.shutdown();
}
