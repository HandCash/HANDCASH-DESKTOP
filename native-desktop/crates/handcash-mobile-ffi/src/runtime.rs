// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Headless mobile wallet runtime dispatching versioned JSON-RPC commands across
//! `ToolboxDbManager`, `WalletEngine`, `DurableStore`, and `Brc39Archive`.

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use handcash_engine::layers::{FreshnessGap, SUSPENSION_GAP_MS};
use handcash_engine::WalletEngine;
use handcash_shell::brc39_archive::Brc39Archive;
use handcash_shell::durable::DurableStore;
use handcash_shell::paths::{set_mobile_paths, MobilePathOverrides};
use handcash_storage::toolbox_db::{is_read_op, ToolboxDbManager};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

pub const MOBILE_FFI_CONTRACT_VERSION: u32 = 1;

/// Callback invoked from Rust worker threads to push coalesced events (e.g. engine patches)
/// to the Capacitor WebView bridge.
pub type EventSink = Arc<dyn Fn(Value) + Send + Sync + 'static>;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MobileConfig {
    pub user_data_dir: String,
    pub durable_dir: String,
    pub brc39_archive_dir: String,
    #[serde(default)]
    pub testnet: bool,
}

pub struct MobileRuntime {
    config: MobileConfig,
    toolbox: ToolboxDbManager,
    engine: Arc<WalletEngine>,
    durable: Arc<DurableStore>,
    archive: Brc39Archive,
    paused_at_ms: Mutex<Option<u64>>,
}

impl MobileRuntime {
    pub fn init(config: MobileConfig, event_sink: Option<EventSink>) -> Result<Arc<Self>, String> {
        let user_data_dir = PathBuf::from(config.user_data_dir.trim());
        let durable_dir = PathBuf::from(config.durable_dir.trim());
        let brc39_archive_dir = PathBuf::from(config.brc39_archive_dir.trim());
        if user_data_dir.as_os_str().is_empty()
            || durable_dir.as_os_str().is_empty()
            || brc39_archive_dir.as_os_str().is_empty()
        {
            return Err("userDataDir, durableDir, and brc39ArchiveDir must be non-empty".into());
        }

        set_mobile_paths(MobilePathOverrides {
            user_data_dir: user_data_dir.clone(),
            durable_dir: durable_dir.clone(),
            brc39_archive_dir: brc39_archive_dir.clone(),
        });

        let durable = DurableStore::open(durable_dir)?;
        let archive = Brc39Archive::open(brc39_archive_dir);
        let toolbox = ToolboxDbManager::new(&user_data_dir);
        let engine = WalletEngine::open(&user_data_dir, config.testnet)
            .map_err(|e| format!("open wallet engine: {e}"))?;

        if let Some(sink) = event_sink {
            engine.set_push_handler(move |patch| {
                if let Ok(payload) = serde_json::to_value(&patch) {
                    sink(json!({
                        "v": MOBILE_FFI_CONTRACT_VERSION,
                        "type": "enginePatch",
                        "payload": payload,
                    }));
                }
            });
        }

        Ok(Arc::new(Self {
            config,
            toolbox,
            engine,
            durable,
            archive,
            paused_at_ms: Mutex::new(None),
        }))
    }

    pub fn shutdown(&self) {
        self.engine.lock();
    }

    /// Execute one JSON-RPC call and return a serialized JSON envelope:
    /// `{"ok":true,"result":...}` or `{"ok":false,"error":"..."}`.
    pub fn invoke_envelope(&self, method: &str, params_json: &str) -> String {
        let parsed = if params_json.trim().is_empty() {
            Ok(json!({}))
        } else {
            serde_json::from_str::<Value>(params_json)
                .map_err(|e| format!("invalid params JSON: {e}"))
        };
        let response = match parsed.and_then(|params| self.invoke(method, &params)) {
            Ok(result) => json!({ "ok": true, "result": result }),
            Err(error) => json!({ "ok": false, "error": error }),
        };
        serde_json::to_string(&response)
            .unwrap_or_else(|_| "{\"ok\":false,\"error\":\"serialize failed\"}".to_string())
    }

    pub fn lifecycle_envelope(&self, event_json: &str) -> String {
        let parsed = if event_json.trim().is_empty() {
            Ok(json!({}))
        } else {
            serde_json::from_str::<Value>(event_json)
                .map_err(|e| format!("invalid lifecycle JSON: {e}"))
        };
        let response = match parsed.and_then(|v| self.handle_lifecycle(&v)) {
            Ok(result) => json!({ "ok": true, "result": result }),
            Err(error) => json!({ "ok": false, "error": error }),
        };
        serde_json::to_string(&response)
            .unwrap_or_else(|_| "{\"ok\":false,\"error\":\"serialize failed\"}".to_string())
    }

    pub fn invoke(&self, method: &str, params: &Value) -> Result<Value, String> {
        match method {
            "runtime.status" => Ok(json!({
                "v": MOBILE_FFI_CONTRACT_VERSION,
                "platform": handcash_platform::PLATFORM,
                "testnet": self.config.testnet,
                "safeStorageAvailable": self.durable.safe_storage_available(),
                "engine": self.engine.status(),
            })),
            "toolboxDb.call" => self.dispatch_toolbox_db(params),
            "engine.activateAccount" => {
                let account_id = req_str(params, "accountId")?;
                let res = self
                    .engine
                    .activate_account(account_id)
                    .map_err(|e| e.to_string())?;
                to_json(res)
            }
            "engine.lock" => {
                self.engine.lock();
                Ok(json!({ "ok": true }))
            }
            "engine.importBrc38" => {
                let account_id = req_str(params, "accountId")?;
                let generation = req_u64(params, "generation")?;
                let json_doc = req_str(params, "json")?.to_string();
                let stats = self
                    .engine
                    .block_on(self.engine.import_brc38(account_id, generation, json_doc))
                    .map_err(|e| e.to_string())?;
                to_json(stats)
            }
            "engine.exportBrc38" => {
                let account_id = req_str(params, "accountId")?;
                let generation = req_u64(params, "generation")?;
                let json_doc = self
                    .engine
                    .block_on(self.engine.export_brc38(account_id, generation))
                    .map_err(|e| e.to_string())?;
                Ok(json!({ "json": json_doc }))
            }
            "engine.readBalance" => {
                let account_id = req_str(params, "accountId")?;
                let generation = req_u64(params, "generation")?;
                let bal = self
                    .engine
                    .block_on(self.engine.read_balance(account_id, generation))
                    .map_err(|e| e.to_string())?;
                to_json(bal)
            }
            "engine.readItemsPage" => {
                let account_id = req_str(params, "accountId")?;
                let generation = req_u64(params, "generation")?;
                let basket = params
                    .get("basket")
                    .and_then(Value::as_str)
                    .unwrap_or("1sat")
                    .to_string();
                let cursor = parse_cursor(params.get("cursor"));
                let limit = params
                    .get("limit")
                    .and_then(Value::as_u64)
                    .unwrap_or(50) as usize;
                let page = self
                    .engine
                    .block_on(
                        self.engine
                            .read_items_page(account_id, generation, basket, cursor, limit),
                    )
                    .map_err(|e| e.to_string())?;
                to_json(page)
            }
            "engine.readActivityPage" => {
                let account_id = req_str(params, "accountId")?;
                let generation = req_u64(params, "generation")?;
                let cursor = parse_cursor(params.get("cursor"));
                let limit = params
                    .get("limit")
                    .and_then(Value::as_u64)
                    .unwrap_or(50) as usize;
                let page = self
                    .engine
                    .block_on(
                        self.engine
                            .read_activity_page(account_id, generation, cursor, limit),
                    )
                    .map_err(|e| e.to_string())?;
                to_json(page)
            }
            "engine.encryptBrc39" => {
                let json_doc = req_str(params, "json")?.to_string();
                let password = req_str(params, "password")?.to_string();
                let bytes = self
                    .engine
                    .block_on(self.engine.encrypt_brc39_async(json_doc, password))
                    .map_err(|e| e.to_string())?;
                Ok(json!({ "bytesBase64": BASE64.encode(bytes) }))
            }
            "engine.decryptBrc39" => {
                let bytes_b64 = req_str(params, "bytesBase64")?;
                let password = req_str(params, "password")?.to_string();
                let bytes = BASE64
                    .decode(bytes_b64.as_bytes())
                    .map_err(|e| format!("invalid bytesBase64: {e}"))?;
                let json_doc = self
                    .engine
                    .block_on(self.engine.decrypt_brc39_async(bytes, password))
                    .map_err(|e| e.to_string())?;
                Ok(json!({ "json": json_doc }))
            }
            "engine.hydrateInputs" => {
                let account_id = req_str(params, "accountId")?;
                let generation = req_u64(params, "generation")?;
                let txids: Vec<String> = params
                    .get("txids")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(ToString::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                let allow_raw = params
                    .get("allowRaw")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let res = self
                    .engine
                    .block_on(
                        self.engine
                            .hydrate_input_txids(account_id, generation, txids, allow_raw),
                    )
                    .map_err(|e| e.to_string())?;
                to_json(res)
            }
            "engine.verifyBeef" => {
                let account_id = req_str(params, "accountId")?;
                let generation = req_u64(params, "generation")?;
                let beef_bytes = decode_beef_param(params)?;
                let subject_txid = params
                    .get("subjectTxid")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                let res = self
                    .engine
                    .block_on(
                        self.engine
                            .verify_beef_spv(account_id, generation, beef_bytes, subject_txid),
                    )
                    .map_err(|e| e.to_string())?;
                to_json(res)
            }
            "engine.verifyBrc150" => {
                let account_id = req_str(params, "accountId")?;
                let generation = req_u64(params, "generation")?;
                let tip_outpoint = req_str(params, "tipOutpoint")?.to_string();
                let expected_origin = params
                    .get("expectedOrigin")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                let seed_beef = decode_optional_beef_param(params)?;
                let verdict = self
                    .engine
                    .block_on(self.engine.verify_brc150(
                        account_id,
                        generation,
                        tip_outpoint,
                        expected_origin,
                        seed_beef,
                    ))
                    .map_err(|e| e.to_string())?;
                to_json(verdict)
            }
            "engine.syncHeaders" => {
                let account_id = req_str(params, "accountId")?;
                let generation = req_u64(params, "generation")?;
                let tip_height = self
                    .engine
                    .block_on(self.engine.sync_headers(account_id, generation))
                    .map_err(|e| e.to_string())?;
                Ok(json!({ "tipHeight": tip_height }))
            }
            "engine.runProofPoll" => {
                let account_id = req_str(params, "accountId")?;
                let generation = req_u64(params, "generation")?;
                let summary = self
                    .engine
                    .block_on(self.engine.run_proof_poll(account_id, generation))
                    .map_err(|e| e.to_string())?;
                to_json(summary)
            }
            "engine.runBrc150Pass" => {
                let account_id = req_str(params, "accountId")?;
                let generation = req_u64(params, "generation")?;
                let max_items = params
                    .get("maxItems")
                    .and_then(Value::as_u64)
                    .unwrap_or(5) as usize;
                let proven = self
                    .engine
                    .block_on(self.engine.run_brc150_pass(account_id, generation, max_items))
                    .map_err(|e| e.to_string())?;
                Ok(json!({ "proven": proven }))
            }
            "engine.sealDeltaSegment" => {
                let account_id = req_str(params, "accountId")?;
                let generation = req_u64(params, "generation")?;
                let seg = self
                    .engine
                    .block_on(self.engine.seal_delta_segment(account_id, generation))
                    .map_err(|e| e.to_string())?;
                to_json(seg)
            }
            "engine.status" => Ok(self.engine.status()),
            "durable.get" => {
                let key = req_str(params, "key")?;
                let val = self.durable.try_get(key)?;
                Ok(val.map(Value::String).unwrap_or(Value::Null))
            }
            "durable.set" => {
                let key = req_str(params, "key")?;
                let value = params.get("value").and_then(Value::as_str).unwrap_or("");
                let allow_replace = params
                    .get("allowVaultIdentityReplace")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                self.durable.try_set(key, value, allow_replace)?;
                Ok(json!({ "ok": true }))
            }
            "durable.remove" => {
                let key = req_str(params, "key")?;
                self.durable.try_remove(key)?;
                Ok(json!({ "ok": true }))
            }
            "durable.keys" => Ok(json!(self.durable.keys())),
            "durable.safeStorageAvailable" => Ok(json!(self.durable.safe_storage_available())),
            "durable.vaultOpenError" => Ok(self
                .durable
                .vault_open_error()
                .map(Value::String)
                .unwrap_or(Value::Null)),
            "brc39Archive.write" => {
                let identity_key = req_str(params, "identityKey")?;
                let bytes_b64 = req_str(params, "bytesBase64")?;
                let exported_at = params.get("exportedAt").and_then(Value::as_u64);
                self.archive.write_snapshot(identity_key, bytes_b64, exported_at)
            }
            "brc39Archive.list" => {
                let identity_key = req_str(params, "identityKey")?;
                Ok(self.archive.list_identity_json(identity_key))
            }
            "brc39Archive.read" => {
                let identity_key = req_str(params, "identityKey")?;
                let id = req_str(params, "id")?;
                self.archive.read_snapshot(identity_key, id)
            }
            "lifecycle.pause" | "lifecycle.resume" | "lifecycle.online" => {
                let mut ev = params.clone();
                if let Some(obj) = ev.as_object_mut() {
                    obj.insert(
                        "event".into(),
                        Value::String(method.trim_start_matches("lifecycle.").into()),
                    );
                }
                self.handle_lifecycle(&ev)
            }
            other => Err(format!("unknown mobile FFI method '{other}'")),
        }
    }

    pub fn handle_lifecycle(&self, event: &Value) -> Result<Value, String> {
        let kind = req_str(event, "event")?;
        let now = event
            .get("nowMs")
            .and_then(Value::as_u64)
            .unwrap_or_else(now_ms_u64);
        match kind {
            "pause" => {
                let mut paused = self.paused_at_ms.lock().unwrap_or_else(|e| e.into_inner());
                *paused = Some(now);
                Ok(json!({ "pausedAtMs": now }))
            }
            "resume" => {
                let prev = self
                    .paused_at_ms
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take();
                let elapsed_ms = prev.map(|p| now.saturating_sub(p)).unwrap_or(0);
                let tick_gap = self.engine.record_holding_serve_tick(now);
                let suspend_gap = elapsed_ms > SUSPENSION_GAP_MS;
                if suspend_gap {
                    self.engine.record_holding_gap(FreshnessGap::ServePause);
                }
                let status = self.engine.status();
                Ok(json!({
                    "elapsedMs": elapsed_ms,
                    "gapDetected": suspend_gap || tick_gap,
                    "holdingNeedsCheck": status["holdingNeedsCheck"],
                }))
            }
            "online" => {
                self.engine.record_holding_gap(FreshnessGap::Online);
                let status = self.engine.status();
                Ok(json!({
                    "gapDetected": true,
                    "holdingNeedsCheck": status["holdingNeedsCheck"],
                }))
            }
            "low_memory" => Ok(json!({ "ok": true })),
            other => Err(format!("unknown lifecycle event '{other}'")),
        }
    }

    fn dispatch_toolbox_db(&self, params: &Value) -> Result<Value, String> {
        let db_name = req_str(params, "dbName")?;
        let op = req_str(params, "op")?;
        let empty = json!({});
        let op_params = params.get("params").unwrap_or(&empty);
        let trx_id = op_params.get("trxId").and_then(Value::as_u64);

        match op {
            "open" => {
                let db = self.toolbox.get_or_open(db_name)?;
                let settings = db.execute_write("ensureSettings", op_params, None)?;
                let counts = db.execute_read("tableCounts", &json!({}), None)?;
                let migrated = db
                    .execute_read("getMeta", &json!({ "key": "migratedFromIdb" }), None)
                    .ok()
                    .and_then(|v| v.as_str().map(|s| s == "1"))
                    .unwrap_or(false);
                Ok(json!({
                    "settings": settings,
                    "migratedFromIdb": migrated,
                    "counts": counts,
                }))
            }
            "close" => Ok(self.toolbox.close(db_name)),
            "dropAllData" => self.toolbox.drop_all_data(db_name),
            "beginTx" => {
                let db = self.toolbox.get_or_open(db_name)?;
                let trx = db.begin_tx()?;
                Ok(json!({ "trxId": trx }))
            }
            "commitTx" => {
                let db = self.toolbox.get_or_open(db_name)?;
                let tid = req_u64(op_params, "trxId")?;
                db.commit_tx(tid)?;
                Ok(Value::Bool(true))
            }
            "rollbackTx" => {
                let db = self.toolbox.get_or_open(db_name)?;
                let tid = req_u64(op_params, "trxId")?;
                db.rollback_tx(tid)?;
                Ok(Value::Bool(true))
            }
            // Read-only existence probe: never creates an empty SQLite file on disk.
            "identitySummary" => {
                let Some(db) = self.toolbox.open_if_exists(db_name)? else {
                    return Ok(json!({ "stored": false, "txCount": Value::Null }));
                };
                db.execute_read("identitySummary", op_params, trx_id)
            }
            other if is_read_op(other) => {
                let db = self.toolbox.get_or_open(db_name)?;
                db.execute_read(other, op_params, trx_id)
            }
            other => {
                let db = self.toolbox.get_or_open(db_name)?;
                db.execute_write(other, op_params, trx_id)
            }
        }
    }
}

fn req_str<'a>(v: &'a Value, field: &str) -> Result<&'a str, String> {
    v.get(field)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("missing string field '{field}'"))
}

fn req_u64(v: &Value, field: &str) -> Result<u64, String> {
    v.get(field)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("missing integer field '{field}'"))
}

fn to_json<T: Serialize>(value: T) -> Result<Value, String> {
    serde_json::to_value(value).map_err(|e| format!("json encode: {e}"))
}

fn parse_cursor(v: Option<&Value>) -> Option<(i64, String)> {
    let val = v?;
    if let Some(arr) = val.as_array() {
        if arr.len() == 2 {
            let k = arr[0].as_i64()?;
            let s = arr[1].as_str()?.to_string();
            return Some((k, s));
        }
    }
    None
}

fn decode_beef_param(params: &Value) -> Result<Vec<u8>, String> {
    if let Some(b64) = params.get("beefBase64").and_then(Value::as_str) {
        return BASE64
            .decode(b64.as_bytes())
            .map_err(|e| format!("invalid beefBase64: {e}"));
    }
    if let Some(arr) = params.get("beefBytes").and_then(Value::as_array) {
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            let b = item
                .as_u64()
                .and_then(|n| u8::try_from(n).ok())
                .ok_or_else(|| "invalid byte in beefBytes".to_string())?;
            out.push(b);
        }
        return Ok(out);
    }
    Err("missing beefBase64 or beefBytes".into())
}

fn decode_optional_beef_param(params: &Value) -> Result<Option<Vec<u8>>, String> {
    if params.get("beefBase64").is_none() && params.get("beefBytes").is_none() {
        return Ok(None);
    }
    decode_beef_param(params).map(Some)
}

fn now_ms_u64() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_config(tag: &str) -> (PathBuf, MobileConfig) {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("hc-mobile-ffi-{tag}-{nanos}"));
        let cfg = MobileConfig {
            user_data_dir: root.to_string_lossy().into_owned(),
            durable_dir: root.join("durable").to_string_lossy().into_owned(),
            brc39_archive_dir: root.join("brc39-archive").to_string_lossy().into_owned(),
            testnet: false,
        };
        (root, cfg)
    }

    #[test]
    fn toolbox_db_roundtrip_and_non_creating_identity_summary() {
        let (root, cfg) = temp_config("toolbox");
        let rt = MobileRuntime::init(cfg, None).unwrap();

        // identitySummary on non-existent DB returns stored=false and creates no file.
        let miss = rt
            .invoke(
                "toolboxDb.call",
                &json!({
                    "dbName": "wallet-toolbox-mainnet",
                    "op": "identitySummary",
                    "params": { "identityKey": "02aabb" }
                }),
            )
            .unwrap();
        assert_eq!(miss["stored"], false);
        assert!(!rt.toolbox.exists_on_disk("wallet-toolbox-mainnet"));

        // Open DB, insert user + tx inside an explicit SQLite transaction, verify summary.
        let opened = rt
            .invoke(
                "toolboxDb.call",
                &json!({
                    "dbName": "wallet-toolbox-mainnet",
                    "op": "open",
                    "params": {
                        "storageName": "wallet-toolbox-mainnet",
                        "storageIdentityKey": "02storage",
                        "chain": "main"
                    }
                }),
            )
            .unwrap();
        assert_eq!(opened["settings"]["dbtype"], "SQLite");

        let trx = rt
            .invoke(
                "toolboxDb.call",
                &json!({ "dbName": "wallet-toolbox-mainnet", "op": "beginTx" }),
            )
            .unwrap();
        let trx_id = trx["trxId"].as_u64().unwrap();

        let uid = rt
            .invoke(
                "toolboxDb.call",
                &json!({
                    "dbName": "wallet-toolbox-mainnet",
                    "op": "insertUser",
                    "params": {
                        "trxId": trx_id,
                        "row": { "identityKey": "02aabb", "activeStorage": "02storage" }
                    }
                }),
            )
            .unwrap()
            .as_i64()
            .unwrap();
        assert_eq!(uid, 1);

        rt.invoke(
            "toolboxDb.call",
            &json!({
                "dbName": "wallet-toolbox-mainnet",
                "op": "commitTx",
                "params": { "trxId": trx_id }
            }),
        )
        .unwrap();

        let found = rt
            .invoke(
                "toolboxDb.call",
                &json!({
                    "dbName": "wallet-toolbox-mainnet",
                    "op": "identitySummary",
                    "params": { "identityKey": "02aabb" }
                }),
            )
            .unwrap();
        assert_eq!(found["stored"], true);
        assert_eq!(found["txCount"], 0);

        rt.shutdown();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn engine_durable_archive_and_suspension_gap_roundtrip() {
        let (root, cfg) = temp_config("engine");
        let events = Arc::new(Mutex::new(Vec::<Value>::new()));
        let sink_events = Arc::clone(&events);
        let rt = MobileRuntime::init(
            cfg,
            Some(Arc::new(move |ev| {
                sink_events.lock().unwrap().push(ev);
            })),
        )
        .unwrap();

        let act = rt
            .invoke("engine.activateAccount", &json!({ "accountId": "acct-mob-1" }))
            .unwrap();
        let gen = act["generation"].as_u64().unwrap();
        assert_eq!(gen, 1);

        let brc38 = json!({
            "brc": 38,
            "tables": {
                "outputBaskets": [{ "basketId": 1, "name": "default" }],
                "transactions": [{ "transactionId": 1, "txid": "22".repeat(32), "status": "completed", "isOutgoing": false, "satoshis": 42000, "description": "Mobile seed" }],
                "outputs": [{ "outputId": 1, "transactionId": 1, "vout": 0, "satoshis": 42000, "basketId": 1, "spendable": true, "change": true }]
            }
        });
        let imp = rt
            .invoke(
                "engine.importBrc38",
                &json!({ "accountId": "acct-mob-1", "generation": gen, "json": brc38.to_string() }),
            )
            .unwrap();
        assert_eq!(imp["utxos"], 1);

        let bal = rt
            .invoke(
                "engine.readBalance",
                &json!({ "accountId": "acct-mob-1", "generation": gen }),
            )
            .unwrap();
        assert_eq!(bal["spendableSats"], 42_000);

        // Durable store round-trip
        rt.invoke("durable.set", &json!({ "key": "pref.currency", "value": "USD" }))
            .unwrap();
        assert_eq!(
            rt.invoke("durable.get", &json!({ "key": "pref.currency" })).unwrap(),
            json!("USD")
        );

        // BRC-39 archive round-trip (payload >= 64 bytes)
        let payload = BASE64.encode(vec![0x5Au8; 96]);
        let written = rt
            .invoke(
                "brc39Archive.write",
                &json!({ "identityKey": "02abcdef12345678", "bytesBase64": payload }),
            )
            .unwrap();
        assert_eq!(written["created"], true);
        let id = written["meta"]["id"].as_str().unwrap().to_string();
        let read_back = rt
            .invoke(
                "brc39Archive.read",
                &json!({ "identityKey": "02abcdef12345678", "id": id }),
            )
            .unwrap();
        assert_eq!(read_back["bytesBase64"], payload);

        // Holding freshness: mark checked, pause, resume > 15s later -> trips gap!
        rt.engine.record_holding_checked_for("acct-mob-1", gen, 1_000_000);
        assert!(!rt.engine.holding_needs_check_for("acct-mob-1", gen));
        rt.handle_lifecycle(&json!({ "event": "pause", "nowMs": 1_000_000 }))
            .unwrap();
        let resumed = rt
            .handle_lifecycle(&json!({ "event": "resume", "nowMs": 1_020_000 }))
            .unwrap();
        assert_eq!(resumed["gapDetected"], true);
        assert_eq!(resumed["holdingNeedsCheck"], true);

        rt.shutdown();
        let _ = std::fs::remove_dir_all(&root);
    }
}
