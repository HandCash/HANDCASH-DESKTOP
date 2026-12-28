// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Sealed per-account private notes (`handcash.notes.v1`).
//!
//! Canonical durable & `account-meta` replication format:
//! ```json
//! { "v": 1, "notes": [{ "id": "<32-hex>", "savedAt": 1700000000000, "sealed": "<base64>" }] }
//! ```
//!
//! Each note body is individually AES-256-GCM sealed under an HKDF-SHA256 key
//! derived from the active account root key (`info = "handcash-private-notes-v2"`,
//! `salt = id`, AAD = `"hc-note/1 {id} {savedAt}"`), matching the original TS
//! `noteStore.ts` / `noteCrypto.ts` wire contract (zero BRC-2 on write, with a
//! read-only legacy BRC-42 HMAC fallback for pre-HKDF beta notes).
//!
//! Legacy Rust bare-array payloads (`[{ "id", "body", "savedAt" }]`) are
//! read losslessly and upgraded in-place to the canonical sealed map envelope.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use handcash_primitives::encoding::encode_hex;
use handcash_primitives::keys::{Counterparty, KeyDeriver, SecretKeyBytes};
use handcash_shell::durable::DurableStore;
use hkdf::Hkdf;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::Sha256;
use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::account_metadata::KEY_PRIVATE_NOTES;
use crate::state::NoteEntry;

pub const NOTES_STORAGE_KEY: &str = KEY_PRIVATE_NOTES;
pub const NOTES_SCHEMA_VERSION: u8 = 1;
const NOTE_HKDF_INFO: &[u8] = b"handcash-private-notes-v2";
const LEGACY_BRC42_PROTOCOL: (u8, &str) = (2, "handcash private notes");
const IV_BYTES: usize = 12;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SealedNoteRecord {
    pub id: String,
    #[serde(alias = "saved_at")]
    pub saved_at: i64,
    pub sealed: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotesEnvelope {
    pub v: u8,
    pub notes: Vec<SealedNoteRecord>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpenedNotes {
    pub notes: Vec<NoteEntry>,
    pub unreadable: usize,
    pub error: Option<String>,
}

#[derive(Clone, Debug)]
enum ParsedRawNote {
    Sealed(SealedNoteRecord),
    LegacyPlaintext(NoteEntry),
}

impl ParsedRawNote {
    fn id(&self) -> &str {
        match self {
            Self::Sealed(s) => &s.id,
            Self::LegacyPlaintext(p) => &p.id,
        }
    }

    fn saved_at(&self) -> i64 {
        match self {
            Self::Sealed(s) => s.saved_at,
            Self::LegacyPlaintext(p) => p.saved_at,
        }
    }

    fn tiebreak(&self) -> &str {
        match self {
            Self::Sealed(s) => &s.sealed,
            Self::LegacyPlaintext(p) => &p.body,
        }
    }
}

use crate::state::now_ms;

pub fn new_note_id() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| "RNG failure generating note id".to_string())?;
    Ok(encode_hex(&bytes))
}

fn note_aad(id: &str, saved_at: i64) -> Vec<u8> {
    format!("hc-note/1 {id} {saved_at}").into_bytes()
}

fn derive_hkdf_note_key(root_key: &SecretKeyBytes, id: &str) -> Result<[u8; 32], String> {
    let hk = Hkdf::<Sha256>::new(Some(id.as_bytes()), root_key.as_bytes());
    let mut out = [0u8; 32];
    hk.expand(NOTE_HKDF_INFO, &mut out)
        .map_err(|_| "HKDF expand failed for private note".to_string())?;
    Ok(out)
}

fn derive_legacy_brc42_note_key(deriver: &KeyDeriver, id: &str) -> Result<[u8; 32], String> {
    let data = format!("hc-note/1 key {id}");
    deriver
        .create_hmac(
            LEGACY_BRC42_PROTOCOL,
            id,
            Counterparty::SelfParty,
            data.as_bytes(),
        )
        .map_err(|e| format!("legacy note key derivation failed: {e}"))
}

pub fn seal_note_body(
    root_key: &SecretKeyBytes,
    id: &str,
    saved_at: i64,
    body: &str,
) -> Result<String, String> {
    let key_bytes = derive_hkdf_note_key(root_key, id)?;
    seal_with_raw_key(&key_bytes, id, saved_at, body)
}

fn seal_with_raw_key(
    key_bytes: &[u8; 32],
    id: &str,
    saved_at: i64,
    body: &str,
) -> Result<String, String> {
    let cipher = Aes256Gcm::new_from_slice(key_bytes).map_err(|e| e.to_string())?;
    let mut iv = [0u8; IV_BYTES];
    SystemRandom::new()
        .fill(&mut iv)
        .map_err(|_| "RNG failure sealing private note".to_string())?;
    let aad = note_aad(id, saved_at);
    let ct = cipher
        .encrypt(
            Nonce::from_slice(&iv),
            Payload {
                msg: body.as_bytes(),
                aad: &aad,
            },
        )
        .map_err(|_| "AES-GCM encrypt failed for private note".to_string())?;
    let mut combined = Vec::with_capacity(IV_BYTES + ct.len());
    combined.extend_from_slice(&iv);
    combined.extend_from_slice(&ct);
    Ok(BASE64.encode(combined))
}

fn open_with_raw_key(
    key_bytes: &[u8; 32],
    id: &str,
    saved_at: i64,
    raw_sealed: &[u8],
) -> Result<String, String> {
    if raw_sealed.len() <= IV_BYTES {
        return Err("sealed note payload is too short".into());
    }
    let cipher = Aes256Gcm::new_from_slice(key_bytes).map_err(|e| e.to_string())?;
    let (iv, ct) = raw_sealed.split_at(IV_BYTES);
    let aad = note_aad(id, saved_at);
    let plain = cipher
        .decrypt(Nonce::from_slice(iv), Payload { msg: ct, aad: &aad })
        .map_err(|_| "AES-GCM decrypt failed".to_string())?;
    String::from_utf8(plain).map_err(|_| "decrypted note is not valid UTF-8".to_string())
}

pub fn open_note_body(
    deriver: &KeyDeriver,
    id: &str,
    saved_at: i64,
    sealed_b64: &str,
) -> Result<String, String> {
    let raw_sealed = BASE64
        .decode(sealed_b64.trim())
        .map_err(|e| format!("invalid sealed note base64: {e}"))?;
    let hkdf_key = derive_hkdf_note_key(deriver.root_key(), id)?;
    if let Ok(plain) = open_with_raw_key(&hkdf_key, id, saved_at, &raw_sealed) {
        return Ok(plain);
    }
    // Read-only fallback for legacy beta notes sealed before HKDF v2.
    let legacy_key = derive_legacy_brc42_note_key(deriver, id)?;
    open_with_raw_key(&legacy_key, id, saved_at, &raw_sealed)
}

fn parse_raw_note_array(arr: &[Value]) -> (Vec<ParsedRawNote>, bool) {
    let mut out = Vec::with_capacity(arr.len());
    let mut saw_legacy_plaintext = false;
    for item in arr {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(id) = obj.get("id").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let saved_at = obj
            .get("savedAt")
            .or_else(|| obj.get("saved_at"))
            .and_then(Value::as_i64)
            .unwrap_or(0);
        if let Some(sealed) = obj.get("sealed").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            out.push(ParsedRawNote::Sealed(SealedNoteRecord {
                id: id.to_string(),
                saved_at,
                sealed: sealed.to_string(),
            }));
        } else if let Some(body) = obj.get("body").and_then(Value::as_str) {
            saw_legacy_plaintext = true;
            out.push(ParsedRawNote::LegacyPlaintext(NoteEntry {
                id: id.to_string(),
                body: body.to_string(),
                saved_at,
            }));
        }
    }
    (out, saw_legacy_plaintext)
}

/// Parse either the canonical `{ "v": 1, "notes": [...] }` map or a legacy Rust
/// bare JSON array `[...]`. Fails closed on corrupt JSON or unrecognized shapes.
fn parse_stored_notes(raw: &str) -> Result<(Vec<ParsedRawNote>, bool), String> {
    let value: Value = serde_json::from_str(raw)
        .map_err(|e| format!("parse notes JSON: {e}"))?;
    match value {
        Value::Object(map) => {
            if let Some(v) = map.get("v") {
                if v.as_u64() != Some(NOTES_SCHEMA_VERSION as u64) {
                    return Err(format!("unsupported notes record version: {v}"));
                }
            }
            let arr = map
                .get("notes")
                .and_then(Value::as_array)
                .ok_or_else(|| "invalid notes record: missing `notes` array".to_string())?;
            let (entries, saw_legacy_plaintext) = parse_raw_note_array(arr);
            let missing_version = map.get("v").is_none();
            Ok((entries, saw_legacy_plaintext || missing_version))
        }
        Value::Array(arr) => {
            let (entries, _) = parse_raw_note_array(&arr);
            Ok((entries, true))
        }
        _ => Err("invalid notes record: expected object or array".into()),
    }
}

fn normalize_to_sealed(
    entries: Vec<ParsedRawNote>,
    root_key: &SecretKeyBytes,
) -> Result<Vec<SealedNoteRecord>, String> {
    let mut by_id: BTreeMap<String, ParsedRawNote> = BTreeMap::new();
    for entry in entries {
        let replace = match by_id.get(entry.id()) {
            None => true,
            Some(prev) => {
                entry.saved_at() > prev.saved_at()
                    || (entry.saved_at() == prev.saved_at() && entry.tiebreak() > prev.tiebreak())
            }
        };
        if replace {
            by_id.insert(entry.id().to_string(), entry);
        }
    }
    let mut sealed_list = Vec::with_capacity(by_id.len());
    for (_, item) in by_id {
        match item {
            ParsedRawNote::Sealed(rec) => sealed_list.push(rec),
            ParsedRawNote::LegacyPlaintext(plain) => {
                let sealed = seal_note_body(root_key, &plain.id, plain.saved_at, &plain.body)?;
                sealed_list.push(SealedNoteRecord {
                    id: plain.id,
                    saved_at: plain.saved_at,
                    sealed,
                });
            }
        }
    }
    sort_sealed_notes(&mut sealed_list);
    Ok(sealed_list)
}

fn sort_sealed_notes(notes: &mut [SealedNoteRecord]) {
    notes.sort_by(|a, b| b.saved_at.cmp(&a.saved_at).then_with(|| a.id.cmp(&b.id)));
}

fn open_sealed_records(records: &[SealedNoteRecord], deriver: &KeyDeriver) -> OpenedNotes {
    let mut notes = Vec::with_capacity(records.len());
    let mut unreadable = 0usize;
    for rec in records {
        match open_note_body(deriver, &rec.id, rec.saved_at, &rec.sealed) {
            Ok(body) => notes.push(NoteEntry {
                id: rec.id.clone(),
                body,
                saved_at: rec.saved_at,
            }),
            Err(_) => unreadable += 1,
        }
    }
    notes.sort_by(|a, b| b.saved_at.cmp(&a.saved_at).then_with(|| a.id.cmp(&b.id)));
    OpenedNotes { notes, unreadable, error: None }
}

/// Open all notes for `key`, migrating any legacy bare-array or plaintext entries
/// to the canonical sealed `{ "v": 1, "notes": [...] }` envelope in-place.
/// Returns `(opened, migrated)`.
pub fn open_notes_from_store(
    durable: &DurableStore,
    key: &str,
    deriver: &KeyDeriver,
) -> (OpenedNotes, bool) {
    let Some(raw) = durable.get(key) else {
        return (OpenedNotes::default(), false);
    };
    let (entries, needs_migration) = match parse_stored_notes(&raw) {
        Ok(parsed) => parsed,
        Err(err) => {
            return (
                OpenedNotes {
                    notes: Vec::new(),
                    unreadable: 1,
                    error: Some(format!("Could not parse stored notes: {err}")),
                },
                false,
            );
        }
    };
    let mut migration_error: Option<String> = None;
    if needs_migration {
        match durable.update_with(key, |current| {
            let Some(cur_raw) = current else {
                return Ok((None, Vec::new()));
            };
            let (cur_entries, _) = parse_stored_notes(&cur_raw)?;
            let sealed_list = normalize_to_sealed(cur_entries, deriver.root_key())?;
            let envelope = NotesEnvelope {
                v: NOTES_SCHEMA_VERSION,
                notes: sealed_list.clone(),
            };
            let encoded = serde_json::to_string(&envelope)
                .map_err(|e| format!("serialize notes envelope: {e}"))?;
            Ok((Some(encoded), sealed_list))
        }) {
            Ok(migrated_records) => {
                return (open_sealed_records(&migrated_records, deriver), true);
            }
            Err(err) => {
                migration_error = Some(format!("Could not migrate notes: {err}"));
            }
        }
    }
    let mut notes = Vec::with_capacity(entries.len());
    let mut unreadable = 0usize;
    for entry in entries {
        match entry {
            ParsedRawNote::Sealed(rec) => {
                match open_note_body(deriver, &rec.id, rec.saved_at, &rec.sealed) {
                    Ok(body) => notes.push(NoteEntry {
                        id: rec.id,
                        body,
                        saved_at: rec.saved_at,
                    }),
                    Err(_) => unreadable += 1,
                }
            }
            ParsedRawNote::LegacyPlaintext(plain) => notes.push(plain),
        }
    }
    notes.sort_by(|a, b| b.saved_at.cmp(&a.saved_at).then_with(|| a.id.cmp(&b.id)));
    (OpenedNotes { notes, unreadable, error: migration_error }, false)
}

/// Save (or delete when `body.trim().is_empty()` and `id.is_some()`) a note atomically
/// in canonical sealed `{ "v": 1, "notes": [...] }` format.
/// Returns `(opened_notes, deleted_id_if_removed)`.
pub fn save_note_in_store(
    durable: &DurableStore,
    key: &str,
    deriver: &KeyDeriver,
    id: Option<&str>,
    body: &str,
) -> Result<(Vec<NoteEntry>, Option<String>), String> {
    let trimmed = body.trim();
    let mut deleted_id: Option<String> = None;
    let records = durable
        .update_with(key, |current| {
            let existing = match current {
                Some(raw) => parse_stored_notes(&raw)? .0,
                None => Vec::new(),
            };
            let mut sealed_list = normalize_to_sealed(existing, deriver.root_key())?;
            if trimmed.is_empty() {
                if let Some(existing_id) = id.map(str::trim).filter(|s| !s.is_empty()) {
                    sealed_list.retain(|n| n.id != existing_id);
                    deleted_id = Some(existing_id.to_string());
                }
            } else {
                let note_id = match id.map(str::trim).filter(|s| !s.is_empty()) {
                    Some(existing_id) => existing_id.to_string(),
                    None => new_note_id()?,
                };
                let saved_at = now_ms();
                let sealed = seal_note_body(deriver.root_key(), &note_id, saved_at, body)?;
                sealed_list.retain(|n| n.id != note_id);
                sealed_list.push(SealedNoteRecord {
                    id: note_id,
                    saved_at,
                    sealed,
                });
            }
            sort_sealed_notes(&mut sealed_list);
            let envelope = NotesEnvelope {
                v: NOTES_SCHEMA_VERSION,
                notes: sealed_list.clone(),
            };
            let encoded = serde_json::to_string(&envelope)
                .map_err(|e| format!("serialize notes envelope: {e}"))?;
            Ok((Some(encoded), sealed_list))
        })
        .map_err(|e| format!("Could not save note: {e}"))?;
    Ok((open_sealed_records(&records, deriver).notes, deleted_id))
}

/// Delete a note by `id` atomically in canonical sealed `{ "v": 1, "notes": [...] }` format.
pub fn delete_note_in_store(
    durable: &DurableStore,
    key: &str,
    deriver: &KeyDeriver,
    id: &str,
) -> Result<Vec<NoteEntry>, String> {
    let target = id.trim();
    let records = durable
        .update_with(key, |current| {
            let existing = match current {
                Some(raw) => parse_stored_notes(&raw)? .0,
                None => Vec::new(),
            };
            let mut sealed_list = normalize_to_sealed(existing, deriver.root_key())?;
            sealed_list.retain(|n| n.id != target);
            sort_sealed_notes(&mut sealed_list);
            let envelope = NotesEnvelope {
                v: NOTES_SCHEMA_VERSION,
                notes: sealed_list.clone(),
            };
            let encoded = serde_json::to_string(&envelope)
                .map_err(|e| format!("serialize notes envelope: {e}"))?;
            Ok((Some(encoded), sealed_list))
        })
        .map_err(|e| format!("Could not delete note: {e}"))?;
    Ok(open_sealed_records(&records, deriver).notes)
}

impl crate::state::AppServices {
    fn active_notes_context(&self) -> Option<(String, String, u32, String, KeyDeriver)> {
        let guard = self.session.lock().ok()?;
        let active = guard.as_ref()?;
        let key = format!(
            "{NOTES_STORAGE_KEY}:wallet:{}:{}:{}",
            active.summary.chain, active.summary.account_index, active.summary.identity_key
        );
        Some((
            key,
            active.summary.chain.clone(),
            active.summary.account_index,
            active.summary.identity_key.clone(),
            active.deriver.clone(),
        ))
    }

    /// Open all private notes for the active account, transparently migrating any legacy
    /// bare-array or plaintext entries to the canonical sealed `{ v: 1, notes: [...] }` map.
    pub fn open_notes(&self) -> OpenedNotes {
        let guard = match self.session.lock() {
            Ok(g) => g,
            Err(_) => {
                return OpenedNotes {
                    notes: Vec::new(),
                    unreadable: 0,
                    error: Some("Could not access wallet session to read notes.".to_string()),
                };
            }
        };
        let Some(active) = guard.as_ref() else {
            return OpenedNotes {
                notes: Vec::new(),
                unreadable: 0,
                error: Some("Unlock your wallet to view notes.".to_string()),
            };
        };
        let key = format!(
            "{NOTES_STORAGE_KEY}:wallet:{}:{}:{}",
            active.summary.chain, active.summary.account_index, active.summary.identity_key
        );
        let deriver = active.deriver.clone();
        drop(guard);
        let (opened, migrated) = open_notes_from_store(&self.durable, &key, &deriver);
        if migrated {
            self.schedule_account_metadata_sync();
        }
        opened
    }

    /// Save (or delete when `body.trim().is_empty()` and `id.is_some()`) a sealed private note,
    /// recording a deletion tombstone when removed and scheduling `account-meta` sync.
    pub fn save_private_note(&self, id: Option<&str>, body: &str) -> Result<Vec<NoteEntry>, String> {
        let (key, chain, account_index, identity_key, deriver) = self
            .active_notes_context()
            .ok_or_else(|| "Could not save note: unlock your wallet first.".to_string())?;
        let (notes, deleted_id) = save_note_in_store(&self.durable, &key, &deriver, id, body)?;
        if let Some(ref removed_id) = deleted_id {
            crate::account_metadata::record_account_tombstone(
                &self.durable,
                &chain,
                account_index,
                &identity_key,
                "notes",
                removed_id,
            );
        }
        self.schedule_account_metadata_sync();
        Ok(notes)
    }

    /// Delete a sealed private note by `id`, recording a deletion tombstone and scheduling
    /// `account-meta` sync.
    pub fn delete_private_note(&self, id: &str) -> Result<Vec<NoteEntry>, String> {
        let (key, chain, account_index, identity_key, deriver) = self
            .active_notes_context()
            .ok_or_else(|| "Could not delete note: unlock your wallet first.".to_string())?;
        let notes = delete_note_in_store(&self.durable, &key, &deriver, id)?;
        crate::account_metadata::record_account_tombstone(
            &self.durable,
            &chain,
            account_index,
            &identity_key,
            "notes",
            id,
        );
        self.schedule_account_metadata_sync();
        Ok(notes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::account_metadata::{
        account_scoped_key, export_account_metadata, import_account_metadata,
        open_account_metadata, record_account_tombstone, seal_account_metadata,
    };
    use serde_json::json;

    fn temp_durable(label: &str) -> std::sync::Arc<DurableStore> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-notes-{label}-{nanos}"));
        DurableStore::open(dir).unwrap()
    }

    fn test_deriver(byte: u8) -> KeyDeriver {
        KeyDeriver::new(SecretKeyBytes::from_bytes([byte; 32]).unwrap())
    }

    #[test]
    fn save_open_edit_delete_canonical_envelope() {
        let durable = temp_durable("canonical");
        let deriver = test_deriver(0x11);
        let ik = deriver.identity_key_hex().unwrap().to_ascii_lowercase();
        let key = account_scoped_key(NOTES_STORAGE_KEY, "main", 5, &ik);

        let (list, deleted) = save_note_in_store(&durable, &key, &deriver, None, "First note\nLine 2").unwrap();
        assert!(deleted.is_none());
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].body, "First note\nLine 2");
        assert_eq!(list[0].id.len(), 32);

        // Disk must store canonical { v: 1, notes: [{ id, savedAt, sealed }] } without plaintext.
        let raw = durable.get(&key).unwrap();
        assert!(!raw.contains("First note"), "plaintext must never be persisted");
        let parsed: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed["v"], 1);
        assert_eq!(parsed["notes"].as_array().unwrap().len(), 1);
        assert!(parsed["notes"][0]["sealed"].as_str().unwrap().len() > 16);

        // Edit existing note by id.
        let note_id = list[0].id.clone();
        let (edited, _) = save_note_in_store(&durable, &key, &deriver, Some(&note_id), "Updated body").unwrap();
        assert_eq!(edited.len(), 1);
        assert_eq!(edited[0].id, note_id);
        assert_eq!(edited[0].body, "Updated body");

        // Open from store returns the updated note.
        let (opened, migrated) = open_notes_from_store(&durable, &key, &deriver);
        assert!(!migrated);
        assert_eq!(opened.unreadable, 0);
        assert_eq!(opened.notes.len(), 1);
        assert_eq!(opened.notes[0].body, "Updated body");

        // Delete removes it cleanly.
        let remaining = delete_note_in_store(&durable, &key, &deriver, &note_id).unwrap();
        assert!(remaining.is_empty());
        let raw_after: Value = serde_json::from_str(&durable.get(&key).unwrap()).unwrap();
        assert_eq!(raw_after, json!({ "v": 1, "notes": [] }));
    }

    #[test]
    fn saving_onto_existing_map_envelope_never_errors_and_preserves_notes() {
        let durable = temp_durable("map-envelope");
        let deriver = test_deriver(0x22);
        let ik = deriver.identity_key_hex().unwrap().to_ascii_lowercase();
        let key = account_scoped_key(NOTES_STORAGE_KEY, "main", 5, &ik);

        // Seed an empty map envelope (the exact shape written by account-meta or TS).
        durable.try_set(&key, &json!({ "v": 1, "notes": [] }).to_string(), false).unwrap();
        let (list, _) = save_note_in_store(&durable, &key, &deriver, None, "Hello map").unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].body, "Hello map");

        // Also verify an unreadable sealed note from another key is preserved, never dropped.
        let foreign_deriver = test_deriver(0x99);
        let foreign_sealed = seal_note_body(foreign_deriver.root_key(), "deadbeefdeadbeefdeadbeefdeadbeef", 1000, "foreign").unwrap();
        let mut env: NotesEnvelope = serde_json::from_str(&durable.get(&key).unwrap()).unwrap();
        env.notes.push(SealedNoteRecord {
            id: "deadbeefdeadbeefdeadbeefdeadbeef".into(),
            saved_at: 1000,
            sealed: foreign_sealed.clone(),
        });
        durable.try_set(&key, &serde_json::to_string(&env).unwrap(), false).unwrap();

        let (list2, _) = save_note_in_store(&durable, &key, &deriver, None, "Second note").unwrap();
        assert_eq!(list2.len(), 2);
        let (opened, _) = open_notes_from_store(&durable, &key, &deriver);
        assert_eq!(opened.notes.len(), 2);
        assert_eq!(opened.unreadable, 1);
        let stored: NotesEnvelope = serde_json::from_str(&durable.get(&key).unwrap()).unwrap();
        assert!(stored.notes.iter().any(|n| n.id == "deadbeefdeadbeefdeadbeefdeadbeef" && n.sealed == foreign_sealed));
    }

    #[test]
    fn legacy_rust_bare_array_migrates_losslessly_to_sealed_envelope() {
        let durable = temp_durable("legacy-array");
        let deriver = test_deriver(0x33);
        let ik = deriver.identity_key_hex().unwrap().to_ascii_lowercase();
        let key = account_scoped_key(NOTES_STORAGE_KEY, "main", 0, &ik);

        let legacy = json!([
            { "id": "note-100-1", "body": "Old Rust plaintext note", "savedAt": 100 },
            { "id": "note-200-2", "body": "Second legacy note", "saved_at": 200 }
        ]);
        durable.try_set(&key, &legacy.to_string(), false).unwrap();

        let (opened, migrated) = open_notes_from_store(&durable, &key, &deriver);
        assert!(migrated);
        assert_eq!(opened.unreadable, 0);
        assert_eq!(opened.notes.len(), 2);
        assert_eq!(opened.notes[0].id, "note-200-2");
        assert_eq!(opened.notes[0].body, "Second legacy note");
        assert_eq!(opened.notes[1].id, "note-100-1");
        assert_eq!(opened.notes[1].body, "Old Rust plaintext note");

        // Disk is now canonical sealed map with zero plaintext.
        let raw = durable.get(&key).unwrap();
        assert!(!raw.contains("Old Rust plaintext note"));
        assert!(!raw.contains("Second legacy note"));
        let parsed: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed["v"], 1);
        assert_eq!(parsed["notes"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn legacy_brc42_sealed_note_opens_read_only_and_tampered_aad_fails() {
        let deriver = test_deriver(0x44);
        let id = "0123456789abcdef0123456789abcdef";
        let saved_at = 1_700_000_000_000i64;
        let legacy_key = derive_legacy_brc42_note_key(&deriver, id).unwrap();
        let legacy_sealed = seal_with_raw_key(&legacy_key, id, saved_at, "Legacy beta secret").unwrap();

        let opened = open_note_body(&deriver, id, saved_at, &legacy_sealed).unwrap();
        assert_eq!(opened, "Legacy beta secret");

        // Wrong savedAt or id must fail AAD verification.
        assert!(open_note_body(&deriver, id, saved_at + 1, &legacy_sealed).is_err());
        assert!(open_note_body(&deriver, "ffffffffffffffffffffffffffffffff", saved_at, &legacy_sealed).is_err());
    }

    #[test]
    fn corrupt_payload_fails_closed_without_overwriting_disk() {
        let durable = temp_durable("corrupt");
        let deriver = test_deriver(0x55);
        let key = "handcash.notes.v1:wallet:main:0:test";
        let corrupt = "{\"unexpected\":true}";
        durable.try_set(key, corrupt, false).unwrap();

        assert!(save_note_in_store(&durable, key, &deriver, None, "New note").is_err());
        assert!(delete_note_in_store(&durable, key, &deriver, "any").is_err());
        assert_eq!(durable.get(key).as_deref(), Some(corrupt));
    }

    #[test]
    fn e2e_account_meta_replicates_sealed_notes_and_tombstones() {
        let dev_a = temp_durable("rep-a");
        let dev_b = temp_durable("rep-b");
        let deriver = test_deriver(0x66);
        let ik = deriver.identity_key_hex().unwrap().to_ascii_lowercase();
        let key = account_scoped_key(NOTES_STORAGE_KEY, "main", 5, &ik);

        let _ = save_note_in_store(&dev_a, &key, &deriver, None, "Keep me").unwrap();
        let (a_notes, _) = save_note_in_store(&dev_a, &key, &deriver, None, "Delete me").unwrap();
        assert_eq!(a_notes.len(), 2);
        let del_id = a_notes.iter().find(|n| n.body == "Delete me").unwrap().id.clone();

        // Replicate both notes to device B.
        let doc1 = export_account_metadata(&dev_a, "main", 5, &ik);
        let sealed1 = seal_account_metadata(deriver.root_key(), &doc1).unwrap();
        let opened1 = open_account_metadata(deriver.root_key(), &ik, &sealed1).unwrap();
        let (_, changed1) = import_account_metadata(&dev_b, "main", 5, &ik, &opened1).unwrap();
        assert!(changed1);

        let (b_opened, _) = open_notes_from_store(&dev_b, &key, &deriver);
        assert_eq!(b_opened.notes.len(), 2);
        assert_eq!(b_opened.unreadable, 0);

        // Device B can immediately save a new note onto the replicated map envelope!
        let (b_after_save, _) = save_note_in_store(&dev_b, &key, &deriver, None, "From B").unwrap();
        assert_eq!(b_after_save.len(), 3);

        // Device A deletes one note and records tombstone; sync to B keeps it deleted.
        delete_note_in_store(&dev_a, &key, &deriver, &del_id).unwrap();
        record_account_tombstone(&dev_a, "main", 5, &ik, "notes", &del_id);
        let doc2 = export_account_metadata(&dev_a, "main", 5, &ik);
        let (_, changed2) = import_account_metadata(&dev_b, "main", 5, &ik, &doc2).unwrap();
        assert!(changed2);

        let (b_final, _) = open_notes_from_store(&dev_b, &key, &deriver);
        assert_eq!(b_final.notes.len(), 2);
        assert!(b_final.notes.iter().any(|n| n.body == "Keep me"));
        assert!(b_final.notes.iter().any(|n| n.body == "From B"));
        assert!(!b_final.notes.iter().any(|n| n.id == del_id));
    }
}
