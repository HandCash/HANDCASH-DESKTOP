// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Interactive Aeon-native UI demo shell saturated with rich, realistic mock data
//! across every screen and state (multi-account profiles, contacts with custom avatars,
//! multi-coin balances, 12+ collectibles with custom generated artwork, stacked activity
//! history, connected apps, chat threads, notes, linked devices, developer keys, and
//! interactive BRC-100 permission modals).
//!
//! Run with:
//!   cargo run --manifest-path native-desktop/Cargo.toml -p handcash-app \
//!     --no-default-features --features aeon --bin handcash-demo
//!
//! Optional flags:
//!   --theme dark|light        Starting appearance (default: dark)
//!   --prompt payment|connect|item  Open with a live BRC-100 permission modal
//!   --no-demo-bar             Hide the floating demo controls pill

use aeon_native::{AeonNativeSession, HeadlessRenderOptions, HeadlessRenderer, NodeId};
use base64::Engine;
use dioxus::html::input_data::MouseButton;
use dioxus::prelude::*;
use handcash_app::brc100_native::{enqueue_demo_permission, PendingPermissionModal};
use handcash_app::state::{
    AcceptedCoins, ChatMessageEntry, ConnectedAppRecord, DeviceWalletRow, HistoryBackupPrefs,
    LabFeature, SessionSummary, APP_ACTIVITY_STORAGE_KEY, BACKUP_CONFIRMED_KEY,
    BSV_USD_STORAGE_KEY, COLLECTABLE_PROVEN_V2_KEY, DEVICE_WALLETS_STORAGE_KEY,
    HISTORY_BACKUP_CONFIRMED_KEY, INSCRIPTION_RESOLUTION_KEY, ITEM_ART_CACHE_KEY,
};
use handcash_app::theme::AppearancePreference;
use handcash_app::ui::permissions::PendingPromptView;
use handcash_app::{AppServices, HandCashApp};
use handcash_storage::{AccountStore, ItemCardRow, UtxoRecord, UtxoState};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

// ── Bundled Custom Generated Demo Artwork (avatars + collectibles) ──
const AVATAR_NOVA_PNG: &[u8] = include_bytes!("../../assets/demo/avatar-nova.png");
const AVATAR_MAYA_PNG: &[u8] = include_bytes!("../../assets/demo/avatar-maya.png");
const AVATAR_KAI_PNG: &[u8] = include_bytes!("../../assets/demo/avatar-kai.png");
const AVATAR_SOREN_PNG: &[u8] = include_bytes!("../../assets/demo/avatar-soren.png");
const AVATAR_AETHER_PNG: &[u8] = include_bytes!("../../assets/demo/avatar-aether.png");
const AVATAR_SILVER_PNG: &[u8] = include_bytes!("../../assets/demo/silver-crest.png");

const ART_RELIC_MEDALLION_PNG: &[u8] = include_bytes!("../../assets/demo/relic-medallion.png");
const ART_SOLAR_ASTROLABE_PNG: &[u8] = include_bytes!("../../assets/demo/solar-astrolabe.png");
const ART_EMERALD_CRYSTAL_PNG: &[u8] = include_bytes!("../../assets/demo/emerald-crystal.png");
const ART_INDIGO_ORB_PNG: &[u8] = include_bytes!("../../assets/demo/indigo-orb.png");
const ART_FROST_CITADEL_PNG: &[u8] = include_bytes!("../../assets/demo/frost-citadel.png");
const ART_CRIMSON_MESH_PNG: &[u8] = include_bytes!("../../assets/demo/crimson-mesh.png");
const ART_CYBER_SCOUT_PNG: &[u8] = include_bytes!("../../assets/demo/cyber-scout.png");
const ART_MECH_SCARAB_PNG: &[u8] = include_bytes!("../../assets/demo/mech-scarab.png");
const ART_GOLD_COIN_PNG: &[u8] = include_bytes!("../../assets/demo/gold-coin.png");

// Deterministic compressed pubkeys for realistic demo contacts & verified studio issuers.
const KEY_NOVA: &str = "0299a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e00";
const KEY_MAYA: &str = "02a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f01";
const KEY_KAI: &str = "03b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f9002";
const KEY_SOREN: &str = "02c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90a103";
const KEY_AETHER: &str = "03d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90a1b204";
const KEY_ELENA: &str = "02e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c305";
const KEY_DEVON: &str = "03f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d406";

static DEMO_PROMPT_SEQ: AtomicU64 = AtomicU64::new(9001);

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn png_b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn png_data_url(bytes: &[u8]) -> String {
    format!("data:image/png;base64,{}", png_b64(bytes))
}

fn fake_txid(tag: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"handcash-demo-tx:");
    hasher.update(tag.as_bytes());
    hex::encode(hasher.finalize())
}

fn account_db_path(root: &Path, account_id: &str) -> std::path::PathBuf {
    let mut hasher = Sha256::new();
    hasher.update(account_id.trim().as_bytes());
    let hash = hex::encode(hasher.finalize());
    root.join("engine-accounts")
        .join(&hash[..24])
        .join("wallet.sqlite3")
}

fn set_claimed_handle(svc: &AppServices, summary: &SessionSummary, handle: &str) {
    let clean = handle.trim().trim_start_matches(['$', '@']);
    let key = format!(
        "handcash.brc100.claimedHandle:wallet:{}:{}:{}",
        summary.chain,
        summary.account_index,
        summary.identity_key.to_ascii_lowercase()
    );
    let payload = json!({
        "handle": clean,
        "display": format!("${clean}"),
        "identityKey": summary.identity_key,
    });
    svc.durable.set(&key, &payload.to_string(), false);
}

fn seed_peer_profile(
    svc: &AppServices,
    chain: &str,
    identity_key: &str,
    name: &str,
    description: &str,
    avatar_png: &[u8],
    ts: i64,
) {
    let ik = identity_key.trim().to_ascii_lowercase();
    let key = format!("handcash.identityProfiles.v1:{chain}:{ik}");
    let payload = json!({
        "identityKey": ik,
        "name": name,
        "description": description,
        "imageDataUrl": png_data_url(avatar_png),
        "updatedAt": ts,
    });
    svc.durable.set(&key, &payload.to_string(), false);
}

struct DemoItemSpec {
    tag: &'static str,
    name: &'static str,
    collection_id: &'static str,
    app: &'static str,
    issuer_key: &'static str,
    signer: &'static str,
    proven: bool,
    art_png: &'static [u8],
    traits: &'static [(&'static str, &'static str)],
}

fn seed_demo_items(
    svc: &AppServices,
    store: &AccountStore,
    chain: &str,
    items: &[DemoItemSpec],
    now: i64,
) -> Vec<(String, String, String)> {
    let mut art_cache = svc
        .durable
        .get(ITEM_ART_CACHE_KEY)
        .and_then(|r| serde_json::from_str::<Map<String, Value>>(&r).ok())
        .unwrap_or_default();
    let mut resolution_cache = svc
        .durable
        .get(INSCRIPTION_RESOLUTION_KEY)
        .and_then(|r| serde_json::from_str::<Map<String, Value>>(&r).ok())
        .unwrap_or_default();
    let proven_key = format!("{COLLECTABLE_PROVEN_V2_KEY}:{chain}");
    let mut proven_cache = svc
        .durable
        .get(&proven_key)
        .and_then(|r| serde_json::from_str::<Map<String, Value>>(&r).ok())
        .unwrap_or_default();

    let mut seeded = Vec::new();
    for (idx, spec) in items.iter().enumerate() {
        let txid = fake_txid(&format!("item-{}", spec.tag));
        let origin_txid = fake_txid(&format!("origin-{}", spec.tag));
        let outpoint = format!("{txid}.0");
        let origin_outpoint = format!("{origin_txid}.0");
        let origin_key = format!("{origin_txid}_0");
        let sort_ts = now - (idx as i64) * 3_600_000;

        let row = ItemCardRow {
            outpoint: outpoint.clone(),
            origin_outpoint: origin_outpoint.clone(),
            basket: "1sat".to_string(),
            authenticity_status: if spec.proven {
                "brc150".to_string()
            } else {
                "unproven".to_string()
            },
            authenticity_reason: if spec.proven {
                None
            } else {
                Some("Awaiting full BRC-150 lineage proof".to_string())
            },
            verified_at_ms: if spec.proven { Some(sort_ts as u64) } else { None },
            issuer_key: Some(spec.issuer_key.to_string()),
            name: spec.name.to_string(),
            mime: "image/png".to_string(),
            art_blob_hash: None,
            sort_key: sort_ts,
        };
        let _ = store.upsert_utxo(
            &UtxoRecord {
                outpoint: outpoint.clone(),
                txid: txid.clone(),
                vout: 0,
                satoshis: 1,
                basket: "1sat".to_string(),
                state: UtxoState::Spendable,
                is_change: false,
                derivation_json: None,
                script_blob_hash: None,
                spent_by_txid: None,
            },
            sort_ts,
        );
        let _ = store.upsert_item(&row, sort_ts);

        art_cache.insert(
            origin_key.clone(),
            json!({
                "mime": "image/png",
                "b64": png_b64(spec.art_png),
            }),
        );

        let trait_vals: Vec<Value> = spec
            .traits
            .iter()
            .map(|(k, v)| json!({ "name": k, "value": v }))
            .collect();
        resolution_cache.insert(
            origin_key.clone(),
            json!({
                "origin": origin_key,
                "mimeType": "image/png",
                "name": spec.name,
                "app": spec.app,
                "collectionId": spec.collection_id,
                "issuer": spec.issuer_key,
                "signer": spec.signer,
                "type": "ord",
                "subType": "collectionItem",
                "traits": trait_vals,
            }),
        );

        if spec.proven {
            proven_cache.insert(
                origin_key.clone(),
                json!({
                    "tier": "brc150",
                    "verifiedAt": sort_ts,
                }),
            );
        }
        seeded.push((outpoint, origin_outpoint, png_data_url(spec.art_png)));
    }

    let _ = svc
        .durable
        .set(ITEM_ART_CACHE_KEY, &Value::Object(art_cache).to_string(), false);
    let _ = svc.durable.set(
        INSCRIPTION_RESOLUTION_KEY,
        &Value::Object(resolution_cache).to_string(),
        false,
    );
    let _ = svc
        .durable
        .set(&proven_key, &Value::Object(proven_cache).to_string(), false);
    seeded
}

fn seed_utxo_coin(svc: &AppServices, summary: &SessionSummary, base: &str, units: u64) {
    let key = format!(
        "{base}:wallet:{}:{}:{}",
        summary.chain, summary.account_index, summary.identity_key
    );
    let txid = fake_txid(&format!("coin-{base}-{}", summary.account_index));
    let payload = json!({
        "coins": {
            format!("{txid}:0"): {
                "source": "claim",
                "litoshi": units,
            }
        },
        "payments": {}
    });
    svc.durable.set(&key, &payload.to_string(), false);
}

fn seed_arc_usd(svc: &AppServices, summary: &SessionSummary, atoms: u64) {
    let key = format!(
        "handcash.arcUsd.v1:wallet:{}:{}:{}",
        summary.chain, summary.account_index, summary.identity_key
    );
    let payload = json!({
        "spendable": atoms.to_string(),
    });
    svc.durable.set(&key, &payload.to_string(), false);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DemoPersona {
    Nova,
    MayaBefore,
    MayaAfter,
}

fn seed_demo_services(
    root: &Path,
    appearance: AppearancePreference,
    persona: DemoPersona,
) -> Result<Arc<AppServices>, String> {
    let now = now_ms();
    let svc = AppServices::open_in(root.to_path_buf(), false)?;
    svc.save_appearance(appearance);
    svc.save_accepted_coins(AcceptedCoins::All);
    svc.set_lab_enabled(LabFeature::ArcUsdc, true);

    // 1. Seed rich FX rates (BSV + 12 fiat currencies + BTC/BCH/LTC/DOGE/ARC-USD).
    let fx_payload = json!({
        "usdPerBsv": 58.42,
        "perBsv": {
            "usd": 58.42,
            "eur": 53.85,
            "gbp": 46.10,
            "jpy": 8910.0,
            "cad": 80.25,
            "aud": 88.60,
            "chf": 51.30,
            "brl": 336.40,
            "krw": 81250.0,
            "mxn": 1168.0,
            "inr": 4915.0,
            "cny": 423.50
        },
        "coinUsdPrices": {
            "btc": 94250.00,
            "bch": 482.50,
            "ltc": 108.40,
            "doge": 0.342,
            "arc-usd": 1.00
        },
        "fetchedAt": now,
    });
    svc.durable.set(BSV_USD_STORAGE_KEY, &fx_payload.to_string(), false);
    svc.reload_fx_rates_from_durable();

    // 2. Create primary vault & account 0 + confirm backups so the shell is clean.
    let is_maya = matches!(persona, DemoPersona::MayaBefore | DemoPersona::MayaAfter);
    let (primary_handle, primary_name, primary_bio, primary_avatar) = if is_maya {
        (
            "maya",
            "Maya Lin",
            "Product Designer & 3D artist at Aether Studio. Building on BSV.",
            AVATAR_MAYA_PNG,
        )
    } else {
        (
            "nova",
            "Nova Sterling",
            "Collector, builder & protocol designer on BSV. Minting digital relics at Aether Studio.",
            AVATAR_NOVA_PNG,
        )
    };
    let (primary, _phrase) = svc.create_vault(primary_handle, "demo-unlock-pass", "main")?;
    svc.durable.set(BACKUP_CONFIRMED_KEY, "1", false);
    svc.durable.set(HISTORY_BACKUP_CONFIRMED_KEY, "1", false);
    set_claimed_handle(&svc, &primary, primary_handle);
    let _ = svc.save_public_identity_profile(
        &primary,
        &primary.identity_key,
        primary_name,
        primary_bio,
        Some(&png_data_url(primary_avatar)),
    );
    let _ = svc.set_signs_issuance(&primary, true);
    // Deterministic demo-only issuer signing key (never holds real funds).
    let _ = svc.import_issuer_private_key(
        &primary,
        "2222222222222222222222222222222222222222222222222222222222222222",
    );

    // 3. Create secondary vault account ($nova-studio) with its own balance & collectibles.
    if let Ok((_row, studio)) = svc.create_vault_account() {
        set_claimed_handle(&svc, &studio, "nova-studio");
        let _ = svc.save_public_identity_profile(
            &studio,
            &studio.identity_key,
            "Nova Studio Treasury",
            "Shared studio royalties, tournament escrow & collector drops.",
            Some(&png_data_url(AVATAR_SILVER_PNG)),
        );
        if let Ok(studio_store) = AccountStore::open(account_db_path(root, &studio.account_id), 1) {
            let utxos = [
                ("studio-u1", 325_000_000u64, UtxoState::Spendable, true),
                ("studio-u2", 100_000_000u64, UtxoState::Spendable, true),
            ];
            for (tag, sats, state, is_change) in utxos {
                let txid = fake_txid(tag);
                let _ = studio_store.upsert_utxo(
                    &UtxoRecord {
                        outpoint: format!("{txid}.0"),
                        txid,
                        vout: 0,
                        satoshis: sats,
                        basket: "default".into(),
                        state,
                        is_change,
                        derivation_json: None,
                        script_blob_hash: None,
                        spent_by_txid: None,
                    },
                    now,
                );
            }
            let studio_items = [
                DemoItemSpec {
                    tag: "studio-gold-coin",
                    name: "Studio Reserve Coin #001",
                    collection_id: "Satoshi Mint",
                    app: "Aether Mint Studio",
                    issuer_key: KEY_AETHER,
                    signer: "Aether Studio",
                    proven: true,
                    art_png: ART_GOLD_COIN_PNG,
                    traits: &[("Edition", "Treasury 1/1"), ("Metal", "24K Gold")],
                },
                DemoItemSpec {
                    tag: "studio-astrolabe",
                    name: "Master Astrolabe Blueprint",
                    collection_id: "Relics of Genesis",
                    app: "Aether Mint Studio",
                    issuer_key: KEY_AETHER,
                    signer: "Aether Studio",
                    proven: true,
                    art_png: ART_SOLAR_ASTROLABE_PNG,
                    traits: &[("Tier", "Prototype"), ("Series", "Genesis")],
                },
            ];
            seed_demo_items(&svc, &studio_store, "main", &studio_items, now);
        }
        let _ = svc.switch_vault_account(0);
    }

    // 4. Seed Account 0 BSV UTXOs.
    let store = AccountStore::open(account_db_path(root, &primary.account_id), 1)
        .map_err(|e| format!("open demo account store: {e}"))?;
    let primary_utxos: Vec<(&str, u64, UtxoState, bool)> = match persona {
        DemoPersona::Nova => vec![
            ("nova-u1", 650_000_000u64, UtxoState::Spendable, true),
            ("nova-u2", 420_000_000u64, UtxoState::Spendable, true),
            ("nova-u3", 285_400_000u64, UtxoState::Spendable, true),
            ("nova-u4", 127_140_000u64, UtxoState::Spendable, true),
            ("nova-u5", 17_460_000u64, UtxoState::UnconfirmedChange, true),
        ],
        DemoPersona::MayaBefore => vec![
            ("maya-u1", 450_000_000u64, UtxoState::Spendable, true),
            ("maya-u2", 256_600_000u64, UtxoState::Spendable, true),
        ],
        DemoPersona::MayaAfter => vec![
            ("maya-u1", 450_000_000u64, UtxoState::Spendable, true),
            ("maya-u2", 256_600_000u64, UtxoState::Spendable, true),
            ("maya-u3-from-nova", 85_000_000u64, UtxoState::Spendable, true),
        ],
    };
    for (tag, sats, state, is_change) in primary_utxos {
        let txid = fake_txid(tag);
        let _ = store.upsert_utxo(
            &UtxoRecord {
                outpoint: format!("{txid}.0"),
                txid,
                vout: 0,
                satoshis: sats,
                basket: "default".into(),
                state,
                is_change,
                derivation_json: None,
                script_blob_hash: None,
                spent_by_txid: None,
            },
            now,
        );
    }

    // 5. Seed multi-coin balances (BTC, BCH, LTC, DOGE, ARC-USD).
    seed_utxo_coin(&svc, &primary, "handcash.btc.v1", 4_250_000); // 0.0425 BTC
    seed_utxo_coin(&svc, &primary, "handcash.bch.v1", 185_000_000); // 1.85 BCH
    seed_utxo_coin(&svc, &primary, "handcash.ltc.v1", 642_000_000); // 6.42 LTC
    seed_utxo_coin(&svc, &primary, "handcash.doge.v1", 425_000_000_000); // 4,250 DOGE
    seed_arc_usd(&svc, &primary, 1_485_250_000); // $1,485.25 USDC

    // 6. Seed Contacts / Friends with custom avatars & peer profiles.
    let first_contact = if is_maya {
        (KEY_NOVA, "Nova Sterling", "nova", "Collector, builder & protocol designer on BSV.", AVATAR_NOVA_PNG)
    } else {
        (KEY_MAYA, "Maya Lin", "maya", "Product Designer & 3D artist at Aether Studio.", AVATAR_MAYA_PNG)
    };
    let contacts = [
        first_contact,
        (KEY_KAI, "Kai Vance", "kai", "SPV & BRC-100 protocol engineer. Rust & cryptography.", AVATAR_KAI_PNG),
        (KEY_SOREN, "Soren Lindqvist", "soren", "Game Director on Neon Frontier. Tournaments every Friday.", AVATAR_SOREN_PNG),
        (KEY_AETHER, "Aether Studio", "aether", "Verified 1Sat Ordinals & BNT digital artifacts publisher.", AVATAR_AETHER_PNG),
        (KEY_ELENA, "Elena Rostova", "elena", "Rare artifacts collector & gallery curator.", AVATAR_SILVER_PNG),
        (KEY_DEVON, "Devon Park", "devon", "Pixel sprite artist & retro arcade developer.", ART_CYBER_SCOUT_PNG),
    ];
    for (ik, name, handle, bio, avatar) in contacts {
        seed_peer_profile(&svc, "main", ik, name, bio, avatar, now);
        let _ = svc.add_friend(ik, Some(&format!("{name} (${handle})")));
    }

    // 7. Seed 12 rich Collectibles across 4 vibrant collections.
    let demo_items = [
        DemoItemSpec {
            tag: "genesis-relic-001",
            name: "Genesis Relic Medallion #001",
            collection_id: "Relics of Genesis",
            app: "Aether Mint Studio",
            issuer_key: KEY_AETHER,
            signer: "Aether Studio",
            proven: true,
            art_png: ART_RELIC_MEDALLION_PNG,
            traits: &[("Rarity", "Mythic"), ("Material", "Orichalcum"), ("Mint", "#1 / 25")],
        },
        DemoItemSpec {
            tag: "solar-astrolabe-007",
            name: "Solar Astrolabe #007",
            collection_id: "Relics of Genesis",
            app: "Aether Mint Studio",
            issuer_key: KEY_AETHER,
            signer: "Aether Studio",
            proven: true,
            art_png: ART_SOLAR_ASTROLABE_PNG,
            traits: &[("Rarity", "Legendary"), ("Alignment", "Solstice"), ("Mint", "#7 / 50")],
        },
        DemoItemSpec {
            tag: "emerald-crystal-019",
            name: "Emerald Mesh Crystal #019",
            collection_id: "Relics of Genesis",
            app: "Aether Mint Studio",
            issuer_key: KEY_AETHER,
            signer: "Aether Studio",
            proven: true,
            art_png: ART_EMERALD_CRYSTAL_PNG,
            traits: &[("Rarity", "Epic"), ("Cut", "Hex Prism"), ("Glow", "Emerald")],
        },
        DemoItemSpec {
            tag: "indigo-orb-042",
            name: "Indigo Nebula Prism #042",
            collection_id: "Aether Artifacts",
            app: "Aether Mint Studio",
            issuer_key: KEY_AETHER,
            signer: "Aether Studio",
            proven: true,
            art_png: ART_INDIGO_ORB_PNG,
            traits: &[("Rarity", "Legendary"), ("Spectrum", "Deep Indigo"), ("Energy", "98%")],
        },
        DemoItemSpec {
            tag: "frost-citadel-003",
            name: "Frost Citadel Keep #003",
            collection_id: "Aether Artifacts",
            app: "HandCash Market",
            issuer_key: KEY_AETHER,
            signer: "Aether Studio",
            proven: true,
            art_png: ART_FROST_CITADEL_PNG,
            traits: &[("Rarity", "Mythic"), ("Biome", "Arctic Spire"), ("Defense", "+42")],
        },
        DemoItemSpec {
            tag: "crimson-lattice-108",
            name: "Crimson Cyber Lattice #108",
            collection_id: "Neon Frontier",
            app: "Neon Frontier Arcade",
            issuer_key: KEY_SOREN,
            signer: "Soren Lindqvist",
            proven: true,
            art_png: ART_CRIMSON_MESH_PNG,
            traits: &[("Rarity", "Epic"), ("Sector", "Grid-9"), ("Season", "S04")],
        },
        DemoItemSpec {
            tag: "cyber-scout-09",
            name: "Cyber Scout Unit-09",
            collection_id: "Neon Frontier",
            app: "Neon Frontier Arcade",
            issuer_key: KEY_SOREN,
            signer: "Soren Lindqvist",
            proven: true,
            art_png: ART_CYBER_SCOUT_PNG,
            traits: &[("Class", "Recon"), ("Speed", "94"), ("Skin", "Emerald Ops")],
        },
        DemoItemSpec {
            tag: "mech-scarab-256",
            name: "Jade Mech Scarab #256",
            collection_id: "Neon Frontier",
            app: "Neon Frontier Arcade",
            issuer_key: KEY_DEVON,
            signer: "Devon Park",
            proven: true,
            art_png: ART_MECH_SCARAB_PNG,
            traits: &[("Class", "Companion"), ("Armor", "Brass-Jade"), ("Level", "12")],
        },
        DemoItemSpec {
            tag: "satoshi-founder-001",
            name: "Satoshi Founder Coin #001",
            collection_id: "Satoshi Mint",
            app: "Aether Mint Studio",
            issuer_key: KEY_AETHER,
            signer: "Aether Studio",
            proven: true,
            art_png: ART_GOLD_COIN_PNG,
            traits: &[("Rarity", "Founder"), ("Weight", "1 oz Au"), ("Year", "2026")],
        },
        DemoItemSpec {
            tag: "genesis-relic-014",
            name: "Genesis Relic Medallion #014",
            collection_id: "Relics of Genesis",
            app: "Aether Mint Studio",
            issuer_key: KEY_AETHER,
            signer: "Aether Studio",
            proven: true,
            art_png: ART_RELIC_MEDALLION_PNG,
            traits: &[("Rarity", "Rare"), ("Material", "Gilded Bronze"), ("Mint", "#14 / 25")],
        },
        DemoItemSpec {
            tag: "silver-founder-crest",
            name: "Titanium Developer Crest #011",
            collection_id: "Satoshi Mint",
            app: "Bitcoin App Playground",
            issuer_key: KEY_KAI,
            signer: "Kai Vance",
            proven: true,
            art_png: AVATAR_SILVER_PNG,
            traits: &[("Role", "Core Builder"), ("Finish", "Brushed Titanium")],
        },
        DemoItemSpec {
            tag: "unproven-ember-shard",
            name: "Unverified Ember Shard #884",
            collection_id: "Aether Artifacts",
            app: "External Indexer",
            issuer_key: KEY_ELENA,
            signer: "Elena Rostova",
            proven: false,
            art_png: ART_INDIGO_ORB_PNG,
            traits: &[("Status", "Pending Verification")],
        },
    ];
    let seeded_items = seed_demo_items(&svc, &store, "main", &demo_items, now);

    // 8. Seed 16 rich Activity entries (with avatars, item thumbnails, stacked batch transfer, pending tx).
    let batch_txid = fake_txid("act-batch-relics");
    let activity_entries = vec![
        json!({
            "id": "demo-act-01",
            "kind": "earned",
            "status": "pending",
            "sats": 125_000_000,
            "txid": fake_txid("act-01"),
            "at": now - 3 * 60_000,
            "from": KEY_SOREN,
            "friendLabel": "Soren Lindqvist ($soren)",
            "title": "Neon Frontier Friday tournament payout",
            "method": "directPayment",
        }),
        json!({
            "id": "demo-act-02",
            "kind": "earned",
            "status": "complete",
            "sats": 85_000_000,
            "txid": fake_txid("act-02"),
            "at": now - 42 * 60_000,
            "from": KEY_MAYA,
            "friendLabel": "Maya Lin ($maya)",
            "title": "Studio sprint milestone split",
            "method": "directPayment",
        }),
        // Stacked 3-item batch delivery from Aether Studio (folds into one rich stack row!).
        json!({
            "id": "demo-act-03a",
            "kind": "earned",
            "status": "complete",
            "sats": 1,
            "txid": batch_txid,
            "at": now - 2 * 3_600_000,
            "from": KEY_AETHER,
            "friendLabel": "Aether Studio ($aether)",
            "origin": "https://studio.aether.art",
            "title": "Relics of Genesis Collector Pack",
            "item": {
                "outpoint": seeded_items[0].0,
                "origin": seeded_items[0].1,
                "name": "Genesis Relic Medallion #001",
                "imageUrl": seeded_items[0].2,
                "verified": true,
            }
        }),
        json!({
            "id": "demo-act-03b",
            "kind": "earned",
            "status": "complete",
            "sats": 1,
            "txid": batch_txid,
            "at": now - 2 * 3_600_000,
            "from": KEY_AETHER,
            "friendLabel": "Aether Studio ($aether)",
            "origin": "https://studio.aether.art",
            "title": "Relics of Genesis Collector Pack",
            "item": {
                "outpoint": seeded_items[1].0,
                "origin": seeded_items[1].1,
                "name": "Solar Astrolabe #007",
                "imageUrl": seeded_items[1].2,
                "verified": true,
            }
        }),
        json!({
            "id": "demo-act-03c",
            "kind": "earned",
            "status": "complete",
            "sats": 1,
            "txid": batch_txid,
            "at": now - 2 * 3_600_000,
            "from": KEY_AETHER,
            "friendLabel": "Aether Studio ($aether)",
            "origin": "https://studio.aether.art",
            "title": "Relics of Genesis Collector Pack",
            "item": {
                "outpoint": seeded_items[2].0,
                "origin": seeded_items[2].1,
                "name": "Emerald Mesh Crystal #019",
                "imageUrl": seeded_items[2].2,
                "verified": true,
            }
        }),
        json!({
            "id": "demo-act-04",
            "kind": "spent",
            "status": "complete",
            "sats": 42_000_000,
            "txid": fake_txid("act-04"),
            "at": now - 5 * 3_600_000,
            "origin": "https://market.handcash.io",
            "counterparty": "HandCash Market",
            "title": "Bought Frost Citadel Keep #003",
            "method": "createAction",
            "item": {
                "outpoint": seeded_items[4].0,
                "origin": seeded_items[4].1,
                "name": "Frost Citadel Keep #003",
                "imageUrl": seeded_items[4].2,
                "verified": true,
            }
        }),
        json!({
            "id": "demo-act-05",
            "kind": "spent",
            "status": "complete",
            "sats": 15_000_000,
            "txid": fake_txid("act-05"),
            "at": now - 9 * 3_600_000,
            "from": KEY_KAI,
            "friendLabel": "Kai Vance ($kai)",
            "title": "Ramen & espresso after v1.3 release",
            "method": "directPayment",
        }),
        json!({
            "id": "demo-act-06",
            "kind": "earned",
            "status": "complete",
            "sats": 1,
            "txid": fake_txid("act-06"),
            "at": now - 18 * 3_600_000,
            "from": KEY_DEVON,
            "friendLabel": "Devon Park ($devon)",
            "origin": "https://arcade.neonfrontier.gg",
            "title": "Minted Jade Mech Scarab #256",
            "item": {
                "outpoint": seeded_items[7].0,
                "origin": seeded_items[7].1,
                "name": "Jade Mech Scarab #256",
                "imageUrl": seeded_items[7].2,
                "verified": true,
            }
        }),
        json!({
            "id": "demo-act-07",
            "kind": "spent",
            "status": "complete",
            "sats": 2_450_000,
            "txid": fake_txid("act-07"),
            "at": now - 26 * 3_600_000,
            "origin": "https://stream.aether.fm",
            "counterparty": "Aether FM Live",
            "title": "Live DJ set tip jar",
            "method": "createAction",
        }),
        json!({
            "id": "demo-act-08",
            "kind": "earned",
            "status": "complete",
            "sats": 310_000_000,
            "txid": fake_txid("act-08"),
            "at": now - 48 * 3_600_000,
            "from": KEY_ELENA,
            "friendLabel": "Elena Rostova ($elena)",
            "title": "Secondary sale royalty — Genesis Drop",
            "method": "directPayment",
        }),
        json!({
            "id": "demo-act-09",
            "kind": "earned",
            "status": "complete",
            "sats": 1,
            "txid": fake_txid("act-09"),
            "at": now - 72 * 3_600_000,
            "from": KEY_AETHER,
            "friendLabel": "Aether Studio ($aether)",
            "origin": "https://studio.aether.art",
            "title": "Satoshi Founder Coin #001",
            "item": {
                "outpoint": seeded_items[8].0,
                "origin": seeded_items[8].1,
                "name": "Satoshi Founder Coin #001",
                "imageUrl": seeded_items[8].2,
                "verified": true,
                "isToken": true,
            }
        }),
        json!({
            "id": "demo-act-10",
            "kind": "spent",
            "status": "complete",
            "sats": 8_900_000,
            "txid": fake_txid("act-10"),
            "at": now - 96 * 3_600_000,
            "origin": "https://arcade.neonfrontier.gg",
            "counterparty": "Neon Frontier Arcade",
            "title": "Season 4 Battle Pass + Arena entry",
            "method": "createAction",
        }),
        json!({
            "id": "demo-act-11",
            "kind": "earned",
            "status": "complete",
            "sats": 540_000_000,
            "txid": fake_txid("act-11"),
            "at": now - 144 * 3_600_000,
            "origin": "https://swap.chronicle.exchange",
            "counterparty": "Chronicle Swap",
            "title": "Swapped 315.00 USDC → 5.40 BSV",
            "method": "createAction",
        }),
        json!({
            "id": "demo-act-12",
            "kind": "spent",
            "status": "complete",
            "sats": 19_500_000,
            "txid": fake_txid("act-12"),
            "at": now - 192 * 3_600_000,
            "from": KEY_DEVON,
            "friendLabel": "Devon Park ($devon)",
            "title": "Custom pixel sprite commission",
            "method": "directPayment",
        }),
    ];
    let mut activity_entries = activity_entries;
    if persona == DemoPersona::MayaAfter {
        activity_entries.insert(0, json!({
            "id": "demo-act-maya-from-nova-item",
            "kind": "earned",
            "status": "complete",
            "sats": 1,
            "txid": fake_txid("act-maya-item-nova"),
            "at": now - 30_000,
            "from": KEY_NOVA,
            "friendLabel": "Nova Sterling ($nova)",
            "title": "Received Solar Astrolabe #007",
            "method": "directPayment",
            "item": {
                "outpoint": seeded_items[1].0,
                "origin": seeded_items[1].1,
                "name": "Solar Astrolabe #007",
                "imageUrl": seeded_items[1].2,
                "verified": true,
            }
        }));
        activity_entries.insert(0, json!({
            "id": "demo-act-maya-from-nova-bsv",
            "kind": "earned",
            "status": "complete",
            "sats": 85_000_000,
            "txid": fake_txid("act-maya-bsv-nova"),
            "at": now - 15_000,
            "from": KEY_NOVA,
            "friendLabel": "Nova Sterling ($nova)",
            "title": "Studio sprint milestone split",
            "method": "directPayment",
        }));
    }
    let act_key = format!(
        "{APP_ACTIVITY_STORAGE_KEY}:{}:{}",
        primary.chain, primary.identity_key
    );
    svc.durable
        .set(&act_key, &Value::Array(activity_entries).to_string(), false);

    // 9. Seed 6 Connected Apps.
    let apps = [
        ("https://market.handcash.io", "HandCash Market", 14, Some(true)),
        ("https://arcade.neonfrontier.gg", "Neon Frontier Arcade", 7, Some(true)),
        ("https://studio.aether.art", "Aether Mint Studio", 5, Some(true)),
        ("https://stream.aether.fm", "Aether FM Live", 3, Some(true)),
        ("https://swap.chronicle.exchange", "Chronicle Swap", 2, Some(false)),
        ("https://docs.brc100.org", "Bitcoin App Playground", 1, Some(false)),
    ];
    for (origin, name, days_ago, accept_incoming) in apps {
        let _ = svc.save_connected_app(ConnectedAppRecord {
            origin: origin.to_string(),
            name: name.to_string(),
            connected_at: now - days_ago * 86_400_000,
            accept_incoming_funds: accept_incoming,
            expires_at: Some(now + 30 * 86_400_000),
        });
    }

    // 10. Seed rich Chat Threads with 4 friends.
    let msg_key = format!(
        "handcash.messages.v1:wallet:{}:{}:{}",
        primary.chain, primary.account_index, primary.identity_key
    );
    let primary_peer_key = if is_maya { KEY_NOVA } else { KEY_MAYA };
    let chats = vec![
        ChatMessageEntry {
            id: "m-maya-1".into(),
            peer_id: primary_peer_key.into(),
            direction: if is_maya { "out" } else { "in" }.into(),
            text: "Hey Nova! Just uploaded the final Genesis Relic shaders — the gold sheen looks unreal on dark mode.".into(),
            at: now - 3_600_000 * 3,
            attachment: None,
        },
        ChatMessageEntry {
            id: "m-maya-2".into(),
            peer_id: primary_peer_key.into(),
            direction: if is_maya { "in" } else { "out" }.into(),
            text: "Saw them in Collectables already! Origin authenticity verified on-device in under a second too.".into(),
            at: now - 3_600_000 * 2 - 1_800_000,
            attachment: None,
        },
        ChatMessageEntry {
            id: "m-maya-3".into(),
            peer_id: primary_peer_key.into(),
            direction: if is_maya { "in" } else { "out" }.into(),
            text: "Sent $49.66 (0.85 BSV) + Solar Astrolabe #007 directly to your wallet!".into(),
            at: now - 42 * 60_000,
            attachment: None,
        },
        ChatMessageEntry {
            id: "m-maya-4".into(),
            peer_id: primary_peer_key.into(),
            direction: if is_maya { "out" } else { "in" }.into(),
            text: "Got both instantly on Mobile! Ready for the Friday drop review at 2pm UTC.".into(),
            at: now - 35 * 60_000,
            attachment: None,
        },
        ChatMessageEntry {
            id: "m-kai-1".into(),
            peer_id: KEY_KAI.into(),
            direction: "in".into(),
            text: "The new native app is flying now — instant startup and silky-smooth tab switches.".into(),
            at: now - 3_600_000 * 10,
            attachment: None,
        },
        ChatMessageEntry {
            id: "m-kai-2".into(),
            peer_id: KEY_KAI.into(),
            direction: "out".into(),
            text: "Seriously crisp. Sent you 0.15 BSV for ramen & espresso earlier!".into(),
            at: now - 3_600_000 * 9,
            attachment: None,
        },
        ChatMessageEntry {
            id: "m-kai-3".into(),
            peer_id: KEY_KAI.into(),
            direction: "in".into(),
            text: "Received! Let me know when you want to test multi-device account holding.".into(),
            at: now - 3_600_000 * 8,
            attachment: None,
        },
        ChatMessageEntry {
            id: "m-soren-1".into(),
            peer_id: KEY_SOREN.into(),
            direction: "in".into(),
            text: "GGs in Season 4 Arena! You finished top 3 with Cyber Scout Unit-09.".into(),
            at: now - 20 * 60_000,
            attachment: None,
        },
        ChatMessageEntry {
            id: "m-soren-2".into(),
            peer_id: KEY_SOREN.into(),
            direction: "in".into(),
            text: "Broadcasting your 1.25 BSV prize payout now — should show as pending in Activity.".into(),
            at: now - 3 * 60_000,
            attachment: None,
        },
        ChatMessageEntry {
            id: "m-aether-1".into(),
            peer_id: KEY_AETHER.into(),
            direction: "in".into(),
            text: "Your Relics of Genesis Collector Pack (3 verified 1Sat artifacts) has been delivered.".into(),
            at: now - 3_600_000 * 2,
            attachment: None,
        },
    ];
    if let Ok(raw) = serde_json::to_string(&chats) {
        svc.durable.set(&msg_key, &raw, false);
    }

    // 11. Seed 5 realistic Encrypted Notes.
    let notes = [
        "Q4 Collector Wishlist — Genesis Relics\n- Solar Astrolabe #007 (acquired)\n- Frost Citadel Keep #003 (acquired)\n- Watch for Obsidian Compass #002 on HandCash Market",
        "BRC-100 App Integration Checklist\n1. Verify origin permission duration prompts\n2. Test monthly spending caps on Neon Frontier Arcade\n3. Confirm BRC-150 lineage proofs on secondary transfers",
        "Studio Treasury Split (60 / 25 / 15)\n- 60% Primary vault ($nova)\n- 25% Studio Treasury ($nova-studio)\n- 15% Artist royalty pool ($maya, $devon)",
        "Hardware & BRC-39 Backup Verification\n- Encrypted BRC-39 snapshot verified on BRC-Cloud\n- Offline mnemonic phrase stored in fireproof safe",
    ];
    for body in notes {
        let _ = svc.save_private_note(None, body);
    }

    // 12. Seed 3 Linked Peer Devices.
    let devices = vec![
        DeviceWalletRow {
            device_id: "dev-macbook-pro-16".into(),
            label: "Nova's MacBook Pro 16\"".into(),
            platform: "darwin".into(),
            peer_base_url: Some("http://192.168.1.42:3321".into()),
            is_local: false,
            identity_key: primary.identity_key.clone(),
            address: Some(primary.address.clone()),
            last_seen_at: Some(now - 90_000),
            online: true,
            linked_at: Some(now - 14 * 86_400_000),
            link_mode: "vault-link".into(),
        },
        DeviceWalletRow {
            device_id: "dev-pixel-9-pro".into(),
            label: "Nova's Pixel 9 Pro".into(),
            platform: "android".into(),
            peer_base_url: Some("http://192.168.1.58:3321".into()),
            is_local: false,
            identity_key: primary.identity_key.clone(),
            address: Some(primary.address.clone()),
            last_seen_at: Some(now - 240_000),
            online: true,
            linked_at: Some(now - 30 * 86_400_000),
            link_mode: "vault-link".into(),
        },
        DeviceWalletRow {
            device_id: "dev-studio-linux".into(),
            label: "Studio Linux Workstation".into(),
            platform: "linux".into(),
            peer_base_url: Some("http://10.0.0.19:3321".into()),
            is_local: false,
            identity_key: primary.identity_key.clone(),
            address: Some(primary.address.clone()),
            last_seen_at: Some(now - 7_200_000),
            online: false,
            linked_at: Some(now - 45 * 86_400_000),
            link_mode: "messagebox".into(),
        },
    ];
    if let Ok(raw) = serde_json::to_string(&devices) {
        svc.durable.set(DEVICE_WALLETS_STORAGE_KEY, &raw, false);
    }

    // 13. Seed Developer Keys & History Backup Prefs.
    let _ = svc.create_dev_key("Aether Mint CLI (Production)");
    let _ = svc.create_dev_key("Neon Frontier Tournament Bot");
    let _ = svc.create_dev_key("Local Staging Signer");
    svc.save_history_backup_prefs(&HistoryBackupPrefs {
        base_url: String::new(),
        last_uploaded_at: Some(now - 12 * 60_000),
        last_error: None,
        high_water_spendable_sats: Some(1_482_540_000),
        high_water_action_count: Some(14),
        ..Default::default()
    });

    svc.bump_patch();
    Ok(svc)
}

fn trigger_demo_prompt(kind: &str) {
    let id = DEMO_PROMPT_SEQ.fetch_add(1, Ordering::Relaxed);
    let modal = match kind {
        "connect" => PendingPermissionModal::Connect(PendingPromptView {
            id,
            kind: "connect".into(),
            origin: "https://arcade.neonfrontier.gg".into(),
            app_name: "Neon Frontier Arcade".into(),
            method: "waitForAuthentication".into(),
            title: "Connect to Neon Frontier Arcade".into(),
            summary: "Neon Frontier Arcade wants to connect to your $nova wallet to verify items and pay arena entry fees.".into(),
            details: vec![
                "Read public identity & handle ($nova)".into(),
                "View owned Neon Frontier collectibles".into(),
                "Request payment approvals up to your limit".into(),
            ],
            grant_duration: "month".into(),
            amount_primary: None,
            amount_secondary: None,
            amount_label: None,
            amount_note: None,
            item_outpoint: None,
            token_id: None,
            item_name: None,
            item_image_url: None,
            preview_kind: None,
            monthly_cap: None,
            signing_required: false,
        }),
        "item" => PendingPermissionModal::Action(PendingPromptView {
            id,
            kind: "action".into(),
            origin: "https://market.handcash.io".into(),
            app_name: "HandCash Market".into(),
            method: "createAction".into(),
            title: "Transfer Emerald Mesh Crystal #019".into(),
            summary: "HandCash Market requests approval to transfer this BRC-150 verified collectible to escrow for listing.".into(),
            details: vec![
                "Collection: Relics of Genesis".into(),
                "Authenticity: BRC-150 Verified (Aether Studio)".into(),
                "Network fee: 0.00000240 BSV (< $0.01)".into(),
            ],
            grant_duration: "once".into(),
            amount_primary: Some("$24.54".into()),
            amount_secondary: Some("0.42 BSV".into()),
            amount_label: Some("Listing price".into()),
            amount_note: Some("1Sat Ordinal escrow transfer".into()),
            item_outpoint: Some(format!("{}.0", fake_txid("item-emerald-crystal-019"))),
            token_id: None,
            item_name: Some("Emerald Mesh Crystal #019".into()),
            item_image_url: Some(png_data_url(ART_EMERALD_CRYSTAL_PNG)),
            preview_kind: Some("item".into()),
            monthly_cap: None,
            signing_required: true,
        }),
        _ => PendingPermissionModal::Action(PendingPromptView {
            id,
            kind: "action".into(),
            origin: "https://market.handcash.io".into(),
            app_name: "HandCash Market".into(),
            method: "createAction".into(),
            title: "Buy Solar Astrolabe #007".into(),
            summary: "Approve payment to purchase Solar Astrolabe #007 (Relics of Genesis) from Aether Studio.".into(),
            details: vec![
                "Recipient: Aether Studio ($aether)".into(),
                "Asset: Solar Astrolabe #007 (BRC-150 Verified)".into(),
                "Network fee: 0.00000180 BSV (< $0.01)".into(),
            ],
            grant_duration: "once".into(),
            amount_primary: Some("$24.54".into()),
            amount_secondary: Some("0.42 BSV".into()),
            amount_label: Some("Total payment".into()),
            amount_note: Some("Instant atomic settlement".into()),
            item_outpoint: Some(format!("{}.0", fake_txid("item-solar-astrolabe-007"))),
            token_id: None,
            item_name: Some("Solar Astrolabe #007".into()),
            item_image_url: Some(png_data_url(ART_SOLAR_ASTROLABE_PNG)),
            preview_kind: Some("item".into()),
            monthly_cap: None,
            signing_required: true,
        }),
    };
    enqueue_demo_permission(modal);
}

#[derive(Clone, Copy)]
struct DemoConfig {
    show_demo_bar: bool,
}

#[component]
fn HandCashDemoRoot() -> Element {
    let cfg = use_context::<DemoConfig>();
    let mut bar_open = use_signal(move || cfg.show_demo_bar);

    rsx! {
        div {
            style: "position: relative; width: 100%; height: 100%; display: flex; flex-direction: column;",
            HandCashApp {}
            if *bar_open.read() {
                div {
                    style: "position: fixed; right: 16px; bottom: 14px; z-index: 9999; display: flex; align-items: center; gap: 6px; padding: 6px 10px; border-radius: 999px; background: rgba(16, 20, 24, 0.90); border: 1px solid rgba(56, 211, 133, 0.35); color: #e8f1ec; font-size: 11px;",
                    span {
                        style: "color: #38d385; font-weight: 600; padding-right: 4px;",
                        "DEMO"
                    }
                    button {
                        style: "padding: 3px 8px; border-radius: 999px; background: rgba(255,255,255,0.08); color: #e8f1ec; border: 1px solid rgba(255,255,255,0.14); font-size: 11px;",
                        onclick: move |_| trigger_demo_prompt("payment"),
                        "Pay Prompt"
                    }
                    button {
                        style: "padding: 3px 8px; border-radius: 999px; background: rgba(255,255,255,0.08); color: #e8f1ec; border: 1px solid rgba(255,255,255,0.14); font-size: 11px;",
                        onclick: move |_| trigger_demo_prompt("connect"),
                        "Connect Prompt"
                    }
                    button {
                        style: "padding: 3px 8px; border-radius: 999px; background: rgba(255,255,255,0.08); color: #e8f1ec; border: 1px solid rgba(255,255,255,0.14); font-size: 11px;",
                        onclick: move |_| trigger_demo_prompt("item"),
                        "Item Prompt"
                    }
                    button {
                        style: "padding: 3px 7px; border-radius: 999px; background: transparent; color: #9eb0a6; border: none; font-size: 11px;",
                        onclick: move |_| bar_open.set(false),
                        "×"
                    }
                }
            }
        }
    }
}

fn capture_find_tab(session: &AeonNativeSession, title: &str) -> Option<NodeId> {
    session
        .tree
        .nodes
        .iter()
        .flatten()
        .find(|n| {
            n.tag() == Some("button")
                && n.attr("role") == Some("tab")
                && n.attr("title") == Some(title)
                && session
                    .layout
                    .get(n.id)
                    .is_some_and(|l| l.abs_rect.width > 10.0 && l.abs_rect.height > 10.0)
        })
        .map(|n| n.id)
}

fn capture_find_button_by_text(session: &AeonNativeSession, label: &str) -> Option<NodeId> {
    session
        .tree
        .nodes
        .iter()
        .flatten()
        .find(|n| {
            n.tag() == Some("button")
                && session
                    .layout
                    .get(n.id)
                    .is_some_and(|l| l.abs_rect.width > 8.0 && l.abs_rect.height > 8.0)
                && session.tree.nodes.iter().flatten().any(|t| {
                    t.text()
                        .map(str::trim)
                        .is_some_and(|s| s.eq_ignore_ascii_case(label))
                        && session.tree.ancestors(t.id).contains(&n.id)
                })
        })
        .map(|n| n.id)
}

fn capture_find_button_by_title(session: &AeonNativeSession, title: &str) -> Option<NodeId> {
    session
        .tree
        .nodes
        .iter()
        .flatten()
        .find(|n| {
            n.tag() == Some("button")
                && (n.attr("title") == Some(title)
                    || n.attr("aria-label")
                        .is_some_and(|a| a.eq_ignore_ascii_case(title) || a.to_ascii_lowercase().contains(&title.to_ascii_lowercase())))
                && session
                    .layout
                    .get(n.id)
                    .is_some_and(|l| l.abs_rect.width > 8.0 && l.abs_rect.height > 8.0)
        })
        .map(|n| n.id)
}

fn capture_find_button_by_class(session: &AeonNativeSession, class_token: &str) -> Option<NodeId> {
    session
        .tree
        .nodes
        .iter()
        .flatten()
        .find(|n| {
            n.tag() == Some("button")
                && n.attr("class")
                    .is_some_and(|c| c.split_whitespace().any(|tok| tok == class_token))
                && session
                    .layout
                    .get(n.id)
                    .is_some_and(|l| l.abs_rect.width > 8.0 && l.abs_rect.height > 8.0)
        })
        .map(|n| n.id)
}

fn prewarm_demo_artwork() {
    let dims = [64, 80, 88, 96, 128, 160, 256, 320, 512];
    let all: &[&[u8]] = &[
        AVATAR_NOVA_PNG,
        AVATAR_MAYA_PNG,
        AVATAR_KAI_PNG,
        AVATAR_SOREN_PNG,
        AVATAR_AETHER_PNG,
        AVATAR_SILVER_PNG,
        ART_RELIC_MEDALLION_PNG,
        ART_SOLAR_ASTROLABE_PNG,
        ART_EMERALD_CRYSTAL_PNG,
        ART_INDIGO_ORB_PNG,
        ART_FROST_CITADEL_PNG,
        ART_CRIMSON_MESH_PNG,
        ART_CYBER_SCOUT_PNG,
        ART_MECH_SCARAB_PNG,
        ART_GOLD_COIN_PNG,
    ];
    for bytes in all {
        let uri = png_data_url(bytes);
        handcash_app::ui::artwork::prewarm_png_bytes(&uri, bytes, &dims);
    }
}

fn capture_click(session: &mut AeonNativeSession, id: NodeId) -> Result<(), String> {
    let rect = session
        .layout
        .get(id)
        .ok_or_else(|| format!("missing layout for {id:?}"))?
        .abs_rect;
    let (x, y) = (rect.x + rect.width / 2.0, rect.y + rect.height / 2.0);
    session.dispatch_pointer_move(x, y);
    session.dispatch_pointer_down(x, y, MouseButton::Primary);
    session.dispatch_pointer_up(x, y, MouseButton::Primary);
    session.sync();
    session.sync();
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut appearance = AppearancePreference::Dark;
    let mut persona = DemoPersona::Nova;
    let mut width: f32 = 1180.0;
    let mut height: f32 = 780.0;
    let mut initial_prompt: Option<String> = None;
    let mut show_demo_bar = true;
    let mut smoke = false;
    let mut capture_dir: Option<std::path::PathBuf> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--theme" => {
                if let Some(val) = args.get(i + 1) {
                    appearance = match val.as_str() {
                        "light" => AppearancePreference::Light,
                        "system" => AppearancePreference::System,
                        _ => AppearancePreference::Dark,
                    };
                    i += 1;
                }
            }
            "--persona" => {
                if let Some(val) = args.get(i + 1) {
                    persona = match val.as_str() {
                        "maya-before" => DemoPersona::MayaBefore,
                        "maya-after" => DemoPersona::MayaAfter,
                        _ => DemoPersona::Nova,
                    };
                    i += 1;
                }
            }
            "--width" => {
                if let Some(val) = args.get(i + 1).and_then(|v| v.parse::<f32>().ok()) {
                    width = val;
                    i += 1;
                }
            }
            "--height" => {
                if let Some(val) = args.get(i + 1).and_then(|v| v.parse::<f32>().ok()) {
                    height = val;
                    i += 1;
                }
            }
            "--prompt" => {
                if let Some(val) = args.get(i + 1) {
                    initial_prompt = Some(val.clone());
                    i += 1;
                }
            }
            "--capture" => {
                if let Some(val) = args.get(i + 1) {
                    capture_dir = Some(std::path::PathBuf::from(val));
                    i += 1;
                }
            }
            "--no-demo-bar" => show_demo_bar = false,
            "--smoke" => smoke = true,
            _ => {}
        }
        i += 1;
    }

    handcash_app::theme::register_bundled_fonts();
    prewarm_demo_artwork();
    let demo_dir = std::env::temp_dir().join(format!("handcash-ui-demo-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&demo_dir);
    let services = seed_demo_services(&demo_dir, appearance, persona)
        .expect("seed HandCash UI demo services");

    if let Some(kind) = initial_prompt.as_deref() {
        trigger_demo_prompt(kind);
    }

    if smoke {
        let snap = services.read_snapshot();
        let accounts = services.list_vault_accounts();
        let friends = services.list_friends();
        let apps = services.list_connected_apps();
        let devices = services.list_peer_devices();
        let notes = services.open_notes().notes;
        let dev_keys = services.list_dev_keys();
        let maya_msgs = services.list_chat_messages(KEY_MAYA);
        let max_batch = snap
            .activity_meta
            .values()
            .map(|m| m.batch_count)
            .max()
            .unwrap_or(0);
        let avatars_in_activity = snap
            .activity_meta
            .values()
            .filter(|m| m.sender_avatar.is_some())
            .count();
        let item_imgs_in_activity = snap
            .activity_meta
            .values()
            .filter(|m| m.item_image.is_some())
            .count();
        println!(
            "DEMO SMOKE: balance={} sats (pending={}), coins=[btc={}, bch={}, ltc={}, doge={}, usdc={}], items={}/art={}, activity={} (max_batch={}, avatars={}, item_imgs={}), own_profile_avatar={}, accounts={}, friends={}, apps={}, devices={}, notes={}, dev_keys={}, maya_msgs={}",
            snap.balance.spendable_sats,
            snap.balance.pending_change_sats,
            snap.held_coins.btc,
            snap.held_coins.bch,
            snap.held_coins.ltc,
            snap.held_coins.doge,
            snap.held_coins.arc_usd,
            snap.items.len(),
            snap.item_art.len(),
            snap.activity.len(),
            max_batch,
            avatars_in_activity,
            item_imgs_in_activity,
            snap.own_profile.as_ref().and_then(|p| p.image_data_url.as_ref()).is_some(),
            accounts.len(),
            friends.len(),
            apps.len(),
            devices.len(),
            notes.len(),
            dev_keys.len(),
            maya_msgs.len(),
        );
        assert!(snap.balance.spendable_sats > 0, "expected non-zero BSV balance");
        assert!(snap.held_coins.any_held(), "expected non-zero multi-coin balances");
        assert_eq!(snap.items.len(), 12, "expected 12 collectibles");
        assert_eq!(snap.item_art.len(), 12, "expected all 12 collectibles to have hydrated art");
        assert!(snap.activity.len() >= 10, "expected rich activity rows");
        assert!(max_batch >= 3, "expected stacked 3-item batch transfer");
        assert!(snap.own_profile.as_ref().and_then(|p| p.image_data_url.as_ref()).is_some(), "expected own profile avatar");
        assert_eq!(accounts.len(), 2, "expected 2 vault accounts");
        assert_eq!(friends.len(), 6, "expected 6 friends");
        assert_eq!(apps.len(), 6, "expected 6 connected apps");
        assert_eq!(devices.len(), 3, "expected 3 linked devices");
        assert_eq!(notes.len(), 4, "expected 4 notes");
        assert_eq!(dev_keys.len(), 3, "expected 3 dev keys");
        assert_eq!(maya_msgs.len(), 4, "expected 4 chat messages with Maya");

        let dom = VirtualDom::new(HandCashDemoRoot);
        dom.provide_root_context(Arc::clone(&services));
        dom.provide_root_context(DemoConfig { show_demo_bar });
        let mut session = aeon_native::AeonNativeSession::from_virtual_dom(dom, 1180.0, 780.0);
        let _ = session.paint_scene();
        println!("DEMO PAINT OK: painted_images={}", session.painted_images().len());
        let _ = std::fs::remove_dir_all(&demo_dir);
        return;
    }

    if let Some(out_dir) = capture_dir {
        std::fs::create_dir_all(&out_dir).expect("create capture dir");
        let mut renderer = HeadlessRenderer::new().expect("HeadlessRenderer::new");
        let dom = VirtualDom::new(HandCashDemoRoot);
        dom.provide_root_context(Arc::clone(&services));
        dom.provide_root_context(DemoConfig { show_demo_bar });
        let mut session = AeonNativeSession::from_virtual_dom(dom, width, height);

        let shots: [(&str, Option<(&str, &str)>); 7] = [
            ("01-activity", None),
            ("02-collectables", Some(("tab", "Collect"))),
            ("03-friends", Some(("tab", "Friends"))),
            ("07-messages", Some(("title", "Messages"))),
            ("04-apps", Some(("tab", "Connect"))),
            ("05-settings", Some(("tab", "Settings"))),
            ("06-send", Some(("button", "Send"))),
        ];

        for (name, action) in shots {
            if let Some((kind, label)) = action {
                let id = match kind {
                    "tab" => capture_find_tab(&session, label),
                    "button" => capture_find_button_by_text(&session, label),
                    "title" => capture_find_button_by_title(&session, label),
                    _ => None,
                };
                match id {
                    Some(node_id) => {
                        if let Err(e) = capture_click(&mut session, node_id) {
                            eprintln!("[capture] click {name} ({label}) failed: {e}");
                        }
                    }
                    None => {
                        if name == "07-messages" {
                            // Desktop layout opens a peer's Messages thread via Friend Details -> Message.
                            if let Some(friend_btn) = capture_find_button_by_text(&session, "Maya Lin")
                                .or_else(|| capture_find_button_by_text(&session, "Nova Sterling"))
                                .or_else(|| capture_find_button_by_class(&session, "friend-card"))
                                .or_else(|| capture_find_button_by_class(&session, "friend-row"))
                            {
                                let _ = capture_click(&mut session, friend_btn);
                                if let Some(msg_btn) = capture_find_button_by_text(&session, "Message") {
                                    let _ = capture_click(&mut session, msg_btn);
                                } else {
                                    eprintln!("[capture] Message button not found inside Friend Details");
                                }
                            } else {
                                eprintln!("[capture] target not found for {name} ({kind}:{label})");
                            }
                        } else {
                            eprintln!("[capture] target not found for {name} ({kind}:{label})");
                        }
                    }
                }
            }
            if name == "02-collectables" {
                if let Some(shelf_btn) =
                    capture_find_button_by_class(&session, "collect-collection-trigger")
                {
                    if let Err(e) = capture_click(&mut session, shelf_btn) {
                        eprintln!("[capture] expand collectables shelf failed: {e}");
                    }
                } else {
                    eprintln!("[capture] collectables shelf trigger not found");
                }
            }
            let _ = session.paint_scene();
            let imgs = session.painted_images().len();
            let nodes = session.tree.nodes.iter().flatten().count();
            for (label, class_tok) in [
                ("ticker-coins-panel", "ticker-coins-panel"),
                ("history-list", "history-list"),
                ("permission-modal", "permission-modal"),
                ("send-form", "send-form"),
                ("btn-primary", "btn-primary"),
            ] {
                if let Some(n) = session.tree.nodes.iter().flatten().find(|n| {
                    n.attr("class").is_some_and(|c| c.split_whitespace().any(|t| t == class_tok))
                        && session.layout.get(n.id).is_some_and(|l| l.abs_rect.width > 10.0 && l.abs_rect.height > 10.0)
                }) {
                    if let Some(l) = session.layout.get(n.id) {
                        let r = l.abs_rect;
                        println!("[bounds] {name} {label}: rx={:.4} ry={:.4} rw={:.4} rh={:.4}", r.x / width, r.y / height, r.width / width, r.height / height);
                    }
                }
            }
            if name == "02-collectables" {
                if let Some(text_node) = session.tree.nodes.iter().flatten().find(|n| {
                    n.text().is_some_and(|t| t.contains("Solar Astrolabe"))
                }) {
                    let card_id = session.tree.ancestors(text_node.id).into_iter().find(|aid| {
                        session.tree.nodes.get(aid.0).and_then(|o| o.as_ref()).is_some_and(|n| {
                            n.attr("class").is_some_and(|c| c.split_whitespace().any(|t| t == "collectable-card" || t == "collectable-tile" || t == "collectable-item"))
                        })
                    }).unwrap_or(text_node.id);
                    if let Some(l) = session.layout.get(card_id) {
                        let r = l.abs_rect;
                        println!("[bounds] {name} solar-astrolabe: rx={:.4} ry={:.4} rw={:.4} rh={:.4}", r.x / width, r.y / height, r.width / width, r.height / height);
                    }
                }
            }
            let frame = renderer
                .render_session(&mut session, HeadlessRenderOptions::default())
                .expect("headless render_session");
            let png_path = out_dir.join(format!("{name}.png"));
            frame.save_png(&png_path).expect("save_png");
            println!("[capture] {name}.png nodes={nodes} painted_images={imgs}");
        }
        let _ = std::fs::remove_dir_all(&demo_dir);
        return;
    }

    let dom = VirtualDom::new(HandCashDemoRoot);
    dom.provide_root_context(Arc::clone(&services));
    dom.provide_root_context(DemoConfig { show_demo_bar });

    aeon_native::run_virtual_dom(
        dom,
        aeon_native::AeonAppConfig {
            title: "HandCash Desktop — Interactive UI Demo".to_string(),
            width: 1180.0,
            height: 780.0,
            ..Default::default()
        },
    );
}
