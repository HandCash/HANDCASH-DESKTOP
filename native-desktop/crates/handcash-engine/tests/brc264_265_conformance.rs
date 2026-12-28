// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! BRC-264 (Quantum-Resistant Wallet Hygiene) & BRC-265 (Denominated Output Bills
//! and Private UTXO Management) conformance and regression test suite.

use handcash_bitcoin::beef::Beef;
use handcash_bitcoin::signer::{
    p2pkh_locking_script, p2pkh_locking_script_from_pubkey, sign_p2pkh_input, verify_p2pkh_input,
    SIGHASH_ALL_FORKID,
};
use handcash_bitcoin::tx::{Transaction, TxInput, TxOutput};
use handcash_engine::bills::{
    build_brc265_bill_output, classify_utxo_hygiene, decompose_into_bills, extract_p2pkh_hash,
    is_bare_p2pk_script, shuffle_with_csprng, BillPolicy, DenominationInventory, HygieneTier,
    KeyProvenance,
};
use handcash_engine::inbox_sweep::{plan_inbox_sweeps, SweepKind};
use handcash_engine::send::{
    select_coins_brc265, SendBsvRequest, SendOutputSpec, BRC29_PROTOCOL, DEFAULT_SAT_PER_KB,
};
use handcash_engine::WalletEngine;
use handcash_primitives::encoding::encode_hex;
use handcash_primitives::keys::{
    hash160, BillRole, Counterparty, KeyDeriver, SecretKeyBytes, UnexposedBillRoot, VaultMaster,
};
use handcash_storage::{pub_key_hash_hex_from_p2pkh, SpendingKeyRecord, UtxoRecord, UtxoState};
use std::collections::{HashMap, HashSet};

fn temp_dir(label: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!(
        "hc-brc265-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn seed_raw_funding_tx(
    engine: &WalletEngine,
    account_id: &str,
    generation: u64,
    outputs: Vec<(u64, Vec<u8>, Option<String>)>,
    tag_seed: u8,
) -> (String, Vec<UtxoRecord>) {
    let tx = Transaction {
        version: 1,
        inputs: vec![TxInput {
            prev_txid: format!("{:02x}", tag_seed).repeat(32),
            prev_vout: 0,
            unlocking_script: vec![0x51],
            sequence: 0xffff_ffff,
        }],
        outputs: outputs
            .iter()
            .map(|(sats, script, _)| TxOutput {
                satoshis: *sats,
                locking_script: script.clone(),
            })
            .collect(),
        lock_time: 0,
    };
    let raw = tx.to_bytes().unwrap();
    let mut beef = Beef::default();
    let txid = beef.merge_raw_tx(&raw).unwrap();
    let rt = engine.runtime_handle();
    rt.block_on(engine.upsert_tx_blob(account_id, generation, txid.clone(), "raw_tx".into(), raw))
        .unwrap();

    let mut records = Vec::new();
    for (vout, (sats, script, deriv)) in outputs.into_iter().enumerate() {
        let rec = UtxoRecord {
            outpoint: format!("{txid}.{vout}"),
            txid: txid.clone(),
            vout: vout as u32,
            satoshis: sats,
            basket: "default".into(),
            state: UtxoState::Spendable,
            is_change: true,
            derivation_json: deriv,
            script_blob_hash: None,
            spent_by_txid: None,
        };
        rt.block_on(engine.upsert_utxo_with_script(account_id, generation, rec.clone(), Some(script)))
            .unwrap();
        records.push(rec);
    }
    (txid, records)
}

#[test]
fn unexposed_hardened_root_isolated_from_identity_and_brc42() {
    let entropy = [0x42u8; 32];
    let master = VaultMaster::from_brc157_entropy(&entropy).unwrap();
    let id_sk = master.account_private_key(0).unwrap();
    let id_pk = id_sk.public_key_compressed().unwrap();
    let id_pkh = hash160(&id_pk);
    let deriver = KeyDeriver::new(id_sk);
    let bill_root = master.unexposed_bill_root(0).unwrap();
    assert!(bill_root.is_independent_of_identity());

    let mut brc42_self_pkhs: HashSet<[u8; 20]> = HashSet::new();
    for i in 0..10 {
        let pk = deriver
            .derive_public_key(BRC29_PROTOCOL, &format!("p{i} s{i}"), Counterparty::SelfParty, true)
            .unwrap();
        brc42_self_pkhs.insert(hash160(&pk));
    }

    let mut seen_pkhs: HashSet<[u8; 20]> = HashSet::new();
    for role in [BillRole::ReceiveBills, BillRole::VaultBills, BillRole::ChangeBills] {
        for idx in 0..5 {
            let (script, pkh) = bill_root.derive_bill_p2pkh_script(role, idx).unwrap();
            assert_eq!(extract_p2pkh_hash(&script), Some(pkh));
            assert!(!is_bare_p2pk_script(&script));
            assert_ne!(pkh, id_pkh, "bill key must never equal HASH160(identityPublicKey)");
            assert!(!brc42_self_pkhs.contains(&pkh), "bill key must not collide with BRC-42 self");
            assert!(seen_pkhs.insert(pkh), "every (role, index) must produce a unique pubKeyHash");
        }
    }
}

#[test]
fn hash_only_receive_template_discloses_no_pubkeys_and_classifies_tier0() {
    let dir = temp_dir("receive-tpl");
    let engine = WalletEngine::open(&dir, true).unwrap();
    let master = VaultMaster::from_brc157_entropy(&[0x11u8; 32]).unwrap();
    let acc_sk = master.account_private_key(0).unwrap();
    let deriver = KeyDeriver::new(acc_sk);
    let bill_root = master.unexposed_bill_root(0).unwrap();
    let acct_id = "test:brc265-recv";
    let act = engine.activate_account(acct_id).unwrap();
    engine
        .set_active_keys(acct_id, act.generation, deriver.clone(), bill_root.clone())
        .unwrap();

    let tpl = engine
        .issue_denominated_receive_template(acct_id, act.generation, 37_500, None)
        .unwrap();
    assert_eq!(tpl.total_satoshis, 37_500);
    let sum: u64 = tpl.outputs.iter().map(|o| o.satoshis).sum();
    assert_eq!(sum, 37_500);
    assert!(tpl.outputs.len() >= 2);

    let mut pkhs = HashSet::new();
    for out in &tpl.outputs {
        assert_eq!(out.locking_script.len(), 25, "must be standard 25-byte P2PKH");
        assert!(!is_bare_p2pk_script(&out.locking_script));
        assert_eq!(out.pub_key_hash.len(), 40);
        assert!(pkhs.insert(out.pub_key_hash.clone()));
        let key_rec = engine
            .get_spending_key(acct_id, act.generation, &out.pub_key_hash)
            .unwrap()
            .expect("receive_bills key must be durably assigned");
        assert_eq!(key_rec.lifecycle_state, "assigned");
        assert_eq!(key_rec.hygiene_tier, "tier0_self_hash_locked");
        assert_eq!(key_rec.provenance, "unexposed_self");
    }

    // Funding an assigned receive_bills output advances it to funded & classifies directly as TIER_0.
    let first = &tpl.outputs[0];
    let next_state = engine
        .record_incoming_key_funding(
            acct_id,
            act.generation,
            &first.pub_key_hash,
            "tier1_counterparty_hash_locked",
            "unexposed_counterparty",
            None,
            None,
        )
        .unwrap();
    assert_eq!(next_state, "funded");
    let key_rec = engine
        .get_spending_key(acct_id, act.generation, &first.pub_key_hash)
        .unwrap()
        .unwrap();
    assert_eq!(key_rec.hygiene_tier, "tier0_self_hash_locked");
    assert_eq!(key_rec.provenance, "unexposed_self");

    let dummy_utxo = UtxoRecord {
        outpoint: "aa.0".into(),
        txid: "aa".repeat(32),
        vout: 0,
        satoshis: first.satoshis,
        basket: "default".into(),
        state: UtxoState::Spendable,
        is_change: true,
        derivation_json: None,
        script_blob_hash: None,
        spent_by_txid: None,
    };
    let hyg = classify_utxo_hygiene(&dummy_utxo, Some(&first.locking_script), Some(&key_rec), None);
    assert_eq!(hyg.tier, HygieneTier::Tier0SelfHashLocked);
    assert_eq!(hyg.provenance, KeyProvenance::UnexposedSelf);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn brc29_inbox_sweep_splits_into_tier0_vault_bills_isolates_contexts_and_retires_keys() {
    let dir = temp_dir("inbox-sweep");
    let engine = WalletEngine::open(&dir, true).unwrap();
    let master = VaultMaster::from_brc157_entropy(&[0x22u8; 32]).unwrap();
    let acc_sk = master.account_private_key(0).unwrap();
    let acc_ik = acc_sk.public_key_hex().unwrap();
    let deriver = KeyDeriver::new(acc_sk);
    let bill_root = master.unexposed_bill_root(0).unwrap();
    let acct_id = format!("test:{acc_ik}");
    let act = engine.activate_account(&acct_id).unwrap();
    engine
        .set_active_keys(&acct_id, act.generation, deriver.clone(), bill_root.clone())
        .unwrap();
    engine.record_holding_checked_for(&acct_id, act.generation, 1_000);

    // Counterparty Alice sends a BRC-29 payment (150,000 sats) -> unexposed_counterparty.
    let alice_sk = SecretKeyBytes::from_hex(&"11".repeat(32)).unwrap();
    let alice_ik = alice_sk.public_key_hex().unwrap();
    let alice_deriver = KeyDeriver::new(alice_sk);
    let alice_pub = alice_deriver
        .derive_public_key(BRC29_PROTOCOL, "YWxpY2U= b3V0MQ==", Counterparty::PublicKeyHex(acc_ik.clone()), false)
        .unwrap();
    let alice_script = p2pkh_locking_script_from_pubkey(&alice_pub);
    let alice_pkh = pub_key_hash_hex_from_p2pkh(&alice_script).unwrap();
    let alice_deriv = serde_json::json!({
        "protocol": "wallet payment",
        "derivationPrefix": "YWxpY2U=",
        "derivationSuffix": "b3V0MQ==",
        "senderIdentityKey": alice_ik,
    })
    .to_string();

    // Counterparty Bob sends a separate BRC-29 payment (35,000 sats) -> distinct privacy context.
    let bob_sk = SecretKeyBytes::from_hex(&"22".repeat(32)).unwrap();
    let bob_ik = bob_sk.public_key_hex().unwrap();
    let bob_deriver = KeyDeriver::new(bob_sk);
    let bob_pub = bob_deriver
        .derive_public_key(BRC29_PROTOCOL, "Ym9i b3V0Mg==", Counterparty::PublicKeyHex(acc_ik.clone()), false)
        .unwrap();
    let bob_script = p2pkh_locking_script_from_pubkey(&bob_pub);
    let bob_pkh = pub_key_hash_hex_from_p2pkh(&bob_script).unwrap();
    let bob_deriv = serde_json::json!({
        "protocol": "wallet payment",
        "derivationPrefix": "Ym9i",
        "derivationSuffix": "b3V0Mg==",
        "senderIdentityKey": bob_ik,
    })
    .to_string();

    // Existing TIER_0 bill (20,000 sats) MUST NOT be pulled into either sweep.
    let (tier0_script, _) = bill_root.derive_bill_p2pkh_script(BillRole::VaultBills, 99).unwrap();
    let tier0_deriv = serde_json::json!({
        "type": "brc265_bill",
        "role": "vault_bills",
        "accountIndex": 0,
        "index": 99,
        "denominationSats": 20_000,
    })
    .to_string();

    // Sub-economic TIER_1 dust (400 sats) from Carol MUST be deferred (SWEEP_DEFERRED_DUST), never subsidized.
    let carol_sk = SecretKeyBytes::from_hex(&"33".repeat(32)).unwrap();
    let carol_ik = carol_sk.public_key_hex().unwrap();
    let carol_deriver = KeyDeriver::new(carol_sk);
    let carol_pub = carol_deriver
        .derive_public_key(BRC29_PROTOCOL, "Y2Fyb2w= ZHVzdA==", Counterparty::PublicKeyHex(acc_ik.clone()), false)
        .unwrap();
    let carol_script = p2pkh_locking_script_from_pubkey(&carol_pub);
    let carol_deriv = serde_json::json!({
        "protocol": "wallet payment",
        "derivationPrefix": "Y2Fyb2w=",
        "derivationSuffix": "ZHVzdA==",
        "senderIdentityKey": carol_ik,
    })
    .to_string();

    seed_raw_funding_tx(&engine, &acct_id, act.generation, vec![(150_000, alice_script, Some(alice_deriv))], 0xa1);
    seed_raw_funding_tx(&engine, &acct_id, act.generation, vec![(35_000, bob_script, Some(bob_deriv))], 0xb2);
    seed_raw_funding_tx(&engine, &acct_id, act.generation, vec![(20_000, tier0_script, Some(tier0_deriv))], 0xc3);
    seed_raw_funding_tx(&engine, &acct_id, act.generation, vec![(400, carol_script, Some(carol_deriv))], 0xd4);

    let policy = BillPolicy::default();
    let rt = engine.runtime_handle();
    let summary = rt
        .block_on(engine.run_inbox_sweep_pass(
            &acct_id,
            act.generation,
            &deriver,
            &bill_root,
            &policy,
            DEFAULT_SAT_PER_KB,
            false,
        ))
        .unwrap();

    // Alice and Bob must be swept in 2 SEPARATE isolated transactions; Carol deferred; TIER_0 untouched.
    assert_eq!(summary.swept_txids.len(), 2, "Alice and Bob must NOT be co-spent");
    assert_eq!(summary.swept_input_count, 2, "only Alice and Bob inputs swept, never TIER_0");
    assert!(summary.created_bill_count >= 3, "sweeps must split into denominated vault_bills");
    assert_eq!(summary.deferred_dust_count, 1, "Carol's 400 sat TIER_1 must be SWEEP_DEFERRED_DUST");

    // Both swept TIER_1 keys must be durably RETIRED before broadcast.
    let alice_key = engine.get_spending_key(&acct_id, act.generation, &alice_pkh).unwrap().unwrap();
    let bob_key = engine.get_spending_key(&acct_id, act.generation, &bob_pkh).unwrap().unwrap();
    assert_eq!(alice_key.lifecycle_state, "retired");
    assert_eq!(bob_key.lifecycle_state, "retired");

    // Second pass must be idempotent (0 new sweeps; only Carol's deferred dust remains).
    let summary2 = rt
        .block_on(engine.run_inbox_sweep_pass(
            &acct_id,
            act.generation,
            &deriver,
            &bill_root,
            &policy,
            DEFAULT_SAT_PER_KB,
            false,
        ))
        .unwrap();
    assert_eq!(summary2.swept_txids.len(), 0);
    assert_eq!(summary2.deferred_dust_count, 1);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn all_or_nothing_key_group_spend_includes_all_utxos_on_same_pubkeyhash() {
    let shared_pkh = [0x77u8; 20];
    let shared_script = p2pkh_locking_script(&shared_pkh);
    let other_pkh = [0x88u8; 20];
    let other_script = p2pkh_locking_script(&other_pkh);

    let u1 = UtxoRecord {
        outpoint: "aa.0".into(),
        txid: "aa".repeat(32),
        vout: 0,
        satoshis: 20_000,
        basket: "default".into(),
        state: UtxoState::Spendable,
        is_change: true,
        derivation_json: Some(r#"{"type":"brc265_bill","role":"vault_bills","index":0}"# .into()),
        script_blob_hash: None,
        spent_by_txid: None,
    };
    let u2 = UtxoRecord {
        outpoint: "bb.0".into(),
        txid: "bb".repeat(32),
        vout: 0,
        satoshis: 15_000,
        basket: "default".into(),
        state: UtxoState::Spendable,
        is_change: true,
        derivation_json: Some(r#"{"type":"brc265_bill","role":"vault_bills","index":0}"# .into()),
        script_blob_hash: None,
        spent_by_txid: None,
    };

    let candidates = vec![
        (u1.clone(), Some(shared_script.clone())),
        (u2.clone(), Some(shared_script)),
    ];
    let outputs = vec![SendOutputSpec {
        locking_script: other_script,
        satoshis: 5_000,
    }];

    let sel = select_coins_brc265(&[], &candidates, &HashMap::new(), None, &outputs, DEFAULT_SAT_PER_KB).unwrap();
    let ops: HashSet<&str> = sel.selected.iter().map(|u| u.outpoint.as_str()).collect();
    assert_eq!(ops.len(), 2, "both U1 and U2 sharing pubKeyHash MUST be spent together");
    assert!(ops.contains("aa.0"));
    assert!(ops.contains("bb.0"));
    assert_eq!(sel.total_in, 35_000);
}

#[test]
fn exact_fit_bill_selection_and_denominated_change_splitting_and_csprng_shuffle() {
    let dir = temp_dir("exact-and-split");
    let engine = WalletEngine::open(&dir, true).unwrap();
    let master = VaultMaster::from_brc157_entropy(&[0x33u8; 32]).unwrap();
    let acc_sk = master.account_private_key(0).unwrap();
    let deriver = KeyDeriver::new(acc_sk);
    let bill_root = master.unexposed_bill_root(0).unwrap();
    let acct_id = "test:brc265-spend";
    let act = engine.activate_account(acct_id).unwrap();
    engine
        .set_active_keys(acct_id, act.generation, deriver.clone(), bill_root.clone())
        .unwrap();
    engine.record_holding_checked_for(acct_id, act.generation, 1_000);

    let mut fund_outs = Vec::new();
    for (idx, denom) in [10_000u64, 20_000, 50_000, 100_000].into_iter().enumerate() {
        let (script, _) = bill_root.derive_bill_p2pkh_script(BillRole::VaultBills, idx as u32).unwrap();
        let deriv = serde_json::json!({
            "type": "brc265_bill",
            "role": "vault_bills",
            "accountIndex": 0,
            "index": idx,
            "denominationSats": denom,
        })
        .to_string();
        fund_outs.push((denom, script, Some(deriv)));
    }
    seed_raw_funding_tx(&engine, acct_id, act.generation, fund_outs, 0xe1);

    let dest_script = p2pkh_locking_script(&[0x55u8; 20]);
    let rt = engine.runtime_handle();

    // 1. Exact-fit changeless spend matching the 20,000 sat bill (19,980 + 20 fee = 20,000).
    let exact_res = rt
        .block_on(engine.send_bsv(
            SendBsvRequest {
                account_id: acct_id.into(),
                generation: act.generation,
                outputs: vec![SendOutputSpec {
                    locking_script: dest_script.clone(),
                    satoshis: 19_980,
                }],
                description: "Exact fit test".into(),
                counterparty: None,
                app_origin: None,
                sat_per_kb: DEFAULT_SAT_PER_KB,
                broadcast: false,
                extra_inputs: Vec::new(),
                extra_new_outputs: Vec::new(),
                tx_type: None,
                mark_items_dirty: false,
            },
            &deriver,
        ))
        .unwrap();
    assert_eq!(exact_res.change_sats, None, "exact-fit bill selection must be changeless");

    // 2. Small payment (5,000 sats) out of remaining bills -> denominated change splitting into fresh change_bills.
    let split_res = rt
        .block_on(engine.send_bsv(
            SendBsvRequest {
                account_id: acct_id.into(),
                generation: act.generation,
                outputs: vec![SendOutputSpec {
                    locking_script: dest_script,
                    satoshis: 2_000,
                }],
                description: "Split change test".into(),
                counterparty: None,
                app_origin: None,
                sat_per_kb: DEFAULT_SAT_PER_KB,
                broadcast: false,
                extra_inputs: Vec::new(),
                extra_new_outputs: Vec::new(),
                tx_type: None,
                mark_items_dirty: false,
            },
            &deriver,
        ))
        .unwrap();
    assert!(split_res.change_sats.unwrap() > 0);
    let parsed_beef = Beef::from_bytes(&split_res.atomic_beef).unwrap();
    let signed_tx = parsed_beef.find_tx(&split_res.txid).unwrap();
    // Every output must be a distinct P2PKH script (no change reuse).
    let out_pkhs: HashSet<[u8; 20]> = signed_tx
        .outputs
        .iter()
        .map(|o| extract_p2pkh_hash(&o.locking_script).unwrap())
        .collect();
    assert_eq!(out_pkhs.len(), signed_tx.outputs.len());

    // 3. BRC-265 §7.6: CSPRNG output shuffling produces non-deterministic permutations across 20 runs.
    let mut first_indices = HashSet::new();
    for _ in 0..20 {
        let mut items = vec![0usize, 1, 2, 3];
        shuffle_with_csprng(&mut items);
        first_indices.insert(items[0]);
    }
    assert!(first_indices.len() >= 2, "CSPRNG shuffle must vary output ordering");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn unsolicited_refunding_to_retired_key_isolates_sweep_and_quarantines_exposed_dust() {
    let dir = temp_dir("exposed-dust");
    let engine = WalletEngine::open(&dir, true).unwrap();
    let master = VaultMaster::from_brc157_entropy(&[0x44u8; 32]).unwrap();
    let acc_sk = master.account_private_key(0).unwrap();
    let deriver = KeyDeriver::new(acc_sk);
    let bill_root = master.unexposed_bill_root(0).unwrap();
    let acct_id = "test:brc264-exposed";
    let act = engine.activate_account(acct_id).unwrap();
    engine
        .set_active_keys(acct_id, act.generation, deriver.clone(), bill_root.clone())
        .unwrap();
    engine.record_holding_checked_for(acct_id, act.generation, 1_000);

    // Create two retired keys K1 and K2 in spending_keys.
    let (k1_script, k1_pkh_bytes) = bill_root.derive_bill_p2pkh_script(BillRole::VaultBills, 10).unwrap();
    let k1_pkh = encode_hex(&k1_pkh_bytes);
    let (k2_script, k2_pkh_bytes) = bill_root.derive_bill_p2pkh_script(BillRole::VaultBills, 11).unwrap();
    let k2_pkh = encode_hex(&k2_pkh_bytes);
    let (clean_script, _) = bill_root.derive_bill_p2pkh_script(BillRole::VaultBills, 12).unwrap();

    // Simulate K1 and K2 having been spent previously (retired) and now receiving unsolicited re-funding.
    // Record K1 and K2 via incoming funding -> retired -> incoming funding again -> exposed.
    let k1_deriv = serde_json::json!({"type":"brc265_bill","role":"vault_bills","accountIndex":0,"index":10}).to_string();
    let k2_deriv = serde_json::json!({"type":"brc265_bill","role":"vault_bills","accountIndex":0,"index":11}).to_string();
    let clean_deriv = serde_json::json!({"type":"brc265_bill","role":"vault_bills","accountIndex":0,"index":12,"denominationSats":50_000}).to_string();

    let mut key_map = HashMap::new();
    key_map.insert(
        k1_pkh.clone(),
        SpendingKeyRecord {
            pub_key_hash: k1_pkh.clone(),
            lifecycle_state: "exposed".into(),
            hygiene_tier: "tier2_exposed_p2pkh".into(),
            provenance: "exposed_onchain".into(),
            role: Some("vault_bills".into()),
            derivation_index: Some(10),
            privacy_context: None,
            created_at_ms: 1000,
            updated_at_ms: 1000,
            retired_at_ms: Some(1000),
        },
    );
    key_map.insert(
        k2_pkh.clone(),
        SpendingKeyRecord {
            pub_key_hash: k2_pkh.clone(),
            lifecycle_state: "exposed".into(),
            hygiene_tier: "tier2_exposed_p2pkh".into(),
            provenance: "exposed_onchain".into(),
            role: Some("vault_bills".into()),
            derivation_index: Some(11),
            privacy_context: None,
            created_at_ms: 1000,
            updated_at_ms: 1000,
            retired_at_ms: Some(1000),
        },
    );

    let u_k1 = UtxoRecord {
        outpoint: "k1.0".into(),
        txid: "11".repeat(32),
        vout: 0,
        satoshis: 25_000,
        basket: "default".into(),
        state: UtxoState::Spendable,
        is_change: true,
        derivation_json: Some(k1_deriv),
        script_blob_hash: None,
        spent_by_txid: None,
    };
    let u_k2_dust = UtxoRecord {
        outpoint: "k2.0".into(),
        txid: "22".repeat(32),
        vout: 0,
        satoshis: 300,
        basket: "default".into(),
        state: UtxoState::Spendable,
        is_change: true,
        derivation_json: Some(k2_deriv),
        script_blob_hash: None,
        spent_by_txid: None,
    };
    let u_clean = UtxoRecord {
        outpoint: "clean.0".into(),
        txid: "33".repeat(32),
        vout: 0,
        satoshis: 50_000,
        basket: "default".into(),
        state: UtxoState::Spendable,
        is_change: true,
        derivation_json: Some(clean_deriv),
        script_blob_hash: None,
        spent_by_txid: None,
    };

    let policy = BillPolicy::default();
    let plan = plan_inbox_sweeps(
        &[
            (u_k1, Some(k1_script), 1000),
            (u_k2_dust, Some(k2_script), 1000),
            (u_clean, Some(clean_script), 1000),
        ],
        &key_map,
        None,
        &policy,
        DEFAULT_SAT_PER_KB,
        2000,
    );

    // K1 (25,000 sats) -> isolated ExposedKeyIsolatedSweep without clean TIER_0.
    assert_eq!(plan.sweeps.len(), 1);
    assert_eq!(plan.sweeps[0].kind, SweepKind::ExposedKeyIsolatedSweep);
    assert_eq!(plan.sweeps[0].inputs.len(), 1);
    assert_eq!(plan.sweeps[0].inputs[0].outpoint, "k1.0");
    // K2 (300 sats dust) -> quarantined as EXPOSED_DUST.
    assert_eq!(plan.exposed_dust_to_quarantine, vec!["k2.0".to_string()]);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn policy_driven_batching_and_utxo_bloat_caps_and_deterministic_rfc6979_signing() {
    // 1. Batching cap: 30 same-counterparty UTXOs batch into max_inputs_per_sweep (10).
    let mut utxos = Vec::new();
    for i in 0u32..30 {
        let mut pkh = [0u8; 20];
        pkh[0..4].copy_from_slice(&i.to_be_bytes());
        let script = p2pkh_locking_script(&pkh);
        let u = UtxoRecord {
            outpoint: format!("{:064x}.0", i + 1),
            txid: format!("{:064x}", i + 1),
            vout: 0,
            satoshis: 2_000,
            basket: "default".into(),
            state: UtxoState::Spendable,
            is_change: true,
            derivation_json: Some(
                serde_json::json!({
                    "protocol": "wallet payment",
                    "derivationPrefix": "cA==",
                    "derivationSuffix": format!("s{i}"),
                    "senderIdentityKey": "02aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                })
                .to_string(),
            ),
            script_blob_hash: None,
            spent_by_txid: None,
        };
        utxos.push((u, Some(script), 1000));
    }
    let policy = BillPolicy {
        max_inputs_per_sweep: 10,
        ..BillPolicy::default()
    };
    let plan = plan_inbox_sweeps(&utxos, &HashMap::new(), None, &policy, DEFAULT_SAT_PER_KB, 5000);
    assert_eq!(plan.sweeps.len(), 1);
    assert_eq!(plan.sweeps[0].inputs.len(), 10, "batching must respect max_inputs_per_sweep");

    // 2. Bloat cap: when total_bills is already at max_total_bills, decomposition stays compact.
    let full_inv = DenominationInventory {
        counts: HashMap::new(),
        total_bills: policy.max_total_bills,
    };
    let decomp = decompose_into_bills(250_000, &full_inv, &policy);
    assert!(decomp.all_outputs().len() <= 3, "saturated bill pool must emit compact outputs");
    assert_eq!(decomp.total_emitted() + decomp.absorbed_to_fee, 250_000);

    // 3. BRC-264 §9.8: RFC 6979 deterministic ECDSA signing produces identical signatures.
    let sk = SecretKeyBytes::from_hex(&"55".repeat(32)).unwrap();
    let lock = p2pkh_locking_script_from_pubkey(&sk.public_key_compressed().unwrap());
    let make_tx = || Transaction {
        version: 1,
        inputs: vec![TxInput {
            prev_txid: "ab".repeat(32),
            prev_vout: 0,
            unlocking_script: Vec::new(),
            sequence: 0xffff_ffff,
        }],
        outputs: vec![TxOutput {
            satoshis: 9_000,
            locking_script: p2pkh_locking_script(&[0x99u8; 20]),
        }],
        lock_time: 0,
    };
    let mut tx1 = make_tx();
    let mut tx2 = make_tx();
    sign_p2pkh_input(&mut tx1, 0, &sk, &lock, 10_000, SIGHASH_ALL_FORKID).unwrap();
    sign_p2pkh_input(&mut tx2, 0, &sk, &lock, 10_000, SIGHASH_ALL_FORKID).unwrap();
    assert_eq!(tx1.inputs[0].unlocking_script, tx2.inputs[0].unlocking_script);
    assert!(verify_p2pkh_input(&tx1, 0, &lock, 10_000).unwrap());

    // 4. BRC-264 §1.1: Key lifecycle monotonicity (cannot regress retired -> assigned).
    let db_path = temp_dir("mono").join("acct.db");
    let store = handcash_storage::AccountStore::open(&db_path, 1).unwrap();
    let bill_root = UnexposedBillRoot::from_seed(&[0x77u8; 64], 0).unwrap();
    let (_, _, key_rec) =
        build_brc265_bill_output(&bill_root, &store, BillRole::VaultBills, 0, 10_000, true, 1000)
            .unwrap();
    store.retire_spending_keys(std::slice::from_ref(&key_rec.pub_key_hash), 2000).unwrap();
    let err = store.register_spending_key(&key_rec, 3000).unwrap_err();
    assert!(err.to_string().contains("BRC-264 violation"));
}

#[test]
fn coin_selection_prefers_mined_bill_and_smaller_unconfirmed_beef() {
    use handcash_engine::send::select_coins_brc265_with_tx_meta;
    use handcash_storage::TxFundingMeta;

    let unconf_pkh = [0x61u8; 20];
    let mined_pkh = [0x62u8; 20];
    let unconf_small_pkh = [0x63u8; 20];
    let dest_script = p2pkh_locking_script(&[0x99u8; 20]);

    let unconf_big_txid = "11".repeat(32);
    let mined_txid = "22".repeat(32);
    let unconf_small_txid = "33".repeat(32);

    let make_bill = |txid: &str, sats: u64, state: UtxoState, idx: u32| UtxoRecord {
        outpoint: format!("{txid}.0"),
        txid: txid.into(),
        vout: 0,
        satoshis: sats,
        basket: "default".into(),
        state,
        is_change: true,
        derivation_json: Some(format!(
            r#"{{"type":"brc265_bill","role":"change_bills","index":{idx}}}"#
        )),
        script_blob_hash: None,
        spent_by_txid: None,
    };

    // Unconfirmed bill has smaller change for a 1,000-sat bounce, but sits on a 120 KB chain.
    let unconf_big = make_bill(&unconf_big_txid, 1_500, UtxoState::UnconfirmedChange, 0);
    let mined_bill = make_bill(&mined_txid, 50_000, UtxoState::Spendable, 1);
    let unconf_small = make_bill(&unconf_small_txid, 5_000, UtxoState::UnconfirmedChange, 2);

    let mut tx_meta = HashMap::new();
    tx_meta.insert(
        unconf_big_txid.clone(),
        TxFundingMeta {
            txid: unconf_big_txid.clone(),
            is_mined: false,
            beef_byte_len: 120_000,
            created_at_ms: 1_000,
            ..Default::default()
        },
    );
    tx_meta.insert(
        mined_txid.clone(),
        TxFundingMeta {
            txid: mined_txid.clone(),
            is_mined: true,
            beef_byte_len: 900,
            created_at_ms: 1_000,
            ..Default::default()
        },
    );
    tx_meta.insert(
        unconf_small_txid.clone(),
        TxFundingMeta {
            txid: unconf_small_txid.clone(),
            is_mined: false,
            beef_byte_len: 1_200,
            created_at_ms: 1_000,
            ..Default::default()
        },
    );

    let outputs = vec![SendOutputSpec {
        locking_script: dest_script,
        satoshis: 1_000,
    }];

    // 1. Mined bill wins over smaller-change unconfirmed bill.
    let candidates = vec![
        (unconf_big.clone(), Some(p2pkh_locking_script(&unconf_pkh))),
        (mined_bill.clone(), Some(p2pkh_locking_script(&mined_pkh))),
    ];
    let sel = select_coins_brc265_with_tx_meta(
        &[],
        &candidates,
        &HashMap::new(),
        &tx_meta,
        None,
        &outputs,
        DEFAULT_SAT_PER_KB,
    )
    .unwrap();
    assert_eq!(sel.selected.len(), 1);
    assert_eq!(sel.selected[0].txid, mined_txid);

    // 2. When only unconfirmed bills exist, smaller cached BEEF wins over bloated chain.
    let unconf_only = vec![
        (unconf_big, Some(p2pkh_locking_script(&unconf_pkh))),
        (unconf_small, Some(p2pkh_locking_script(&unconf_small_pkh))),
    ];
    let sel2 = select_coins_brc265_with_tx_meta(
        &[],
        &unconf_only,
        &HashMap::new(),
        &tx_meta,
        None,
        &outputs,
        DEFAULT_SAT_PER_KB,
    )
    .unwrap();
    assert_eq!(sel2.selected.len(), 1);
    assert_eq!(sel2.selected[0].txid, unconf_small_txid);
}

#[test]
fn coin_selection_excludes_rejected_and_oversized_beef_and_prefers_confirmed_tier1_over_unconfirmed_tier0() {
    use handcash_engine::send::{select_coins_brc265_with_tx_meta, MAX_SPEND_BEEF_BYTES};
    use handcash_storage::TxFundingMeta;

    let dest_script = p2pkh_locking_script(&[0x99u8; 20]);
    let outputs = vec![SendOutputSpec {
        locking_script: dest_script,
        satoshis: 100_000,
    }];

    let rejected_txid = "aa".repeat(32);
    let oversized_txid = "bb".repeat(32);
    let unconf_t0_txid = "cc".repeat(32);
    let mined_t1_txid = "dd".repeat(32);

    let make_t0 = |txid: &str, sats: u64, idx: u32| UtxoRecord {
        outpoint: format!("{txid}.0"),
        txid: txid.into(),
        vout: 0,
        satoshis: sats,
        basket: "default".into(),
        state: UtxoState::UnconfirmedChange,
        is_change: true,
        derivation_json: Some(format!(
            r#"{{"type":"brc265_bill","role":"change_bills","index":{idx}}}"#
        )),
        script_blob_hash: None,
        spent_by_txid: None,
    };

    let rejected_u = make_t0(&rejected_txid, 300_000, 0);
    let oversized_u = make_t0(&oversized_txid, 300_000, 1);
    let unconf_t0_u = make_t0(&unconf_t0_txid, 300_000, 2);
    let mined_t1_u = UtxoRecord {
        outpoint: format!("{mined_t1_txid}.0"),
        txid: mined_t1_txid.clone(),
        vout: 0,
        satoshis: 2_000_000,
        basket: "default".into(),
        state: UtxoState::Spendable,
        is_change: false,
        derivation_json: Some(
            r#"{"derivationPrefix":"cHJlZml4","derivationSuffix":"c3VmZml4"}"#
                .into(),
        ),
        script_blob_hash: None,
        spent_by_txid: None,
    };

    let mut tx_meta = HashMap::new();
    tx_meta.insert(
        rejected_txid.clone(),
        TxFundingMeta {
            txid: rejected_txid.clone(),
            is_mined: false,
            beef_byte_len: 1_500,
            created_at_ms: 1_000,
            is_rejected: true,
            is_queued: true,
        },
    );
    tx_meta.insert(
        oversized_txid.clone(),
        TxFundingMeta {
            txid: oversized_txid.clone(),
            is_mined: false,
            beef_byte_len: MAX_SPEND_BEEF_BYTES + 1,
            created_at_ms: 1_000,
            is_rejected: false,
            is_queued: false,
        },
    );
    tx_meta.insert(
        unconf_t0_txid.clone(),
        TxFundingMeta {
            txid: unconf_t0_txid.clone(),
            is_mined: false,
            beef_byte_len: 2_000,
            created_at_ms: 1_000,
            is_rejected: false,
            is_queued: false,
        },
    );
    tx_meta.insert(
        mined_t1_txid.clone(),
        TxFundingMeta {
            txid: mined_t1_txid.clone(),
            is_mined: true,
            beef_byte_len: 1_000,
            created_at_ms: 1_000,
            is_rejected: false,
            is_queued: false,
        },
    );

    // 1. Rejected and over-cap BEEF unconfirmed change must be excluded completely.
    let toxic_only = vec![
        (rejected_u, Some(p2pkh_locking_script(&[0x71u8; 20]))),
        (oversized_u, Some(p2pkh_locking_script(&[0x72u8; 20]))),
    ];
    assert!(select_coins_brc265_with_tx_meta(
        &[],
        &toxic_only,
        &HashMap::new(),
        &tx_meta,
        None,
        &outputs,
        DEFAULT_SAT_PER_KB,
    )
    .is_err());

    // 2. Confirmed TIER_1 wins over unconfirmed TIER_0 change.
    let mixed = vec![
        (unconf_t0_u, Some(p2pkh_locking_script(&[0x73u8; 20]))),
        (mined_t1_u, Some(p2pkh_locking_script(&[0x74u8; 20]))),
    ];
    let sel = select_coins_brc265_with_tx_meta(
        &[],
        &mixed,
        &HashMap::new(),
        &tx_meta,
        None,
        &outputs,
        DEFAULT_SAT_PER_KB,
    )
    .unwrap();
    assert_eq!(sel.selected.len(), 1);
    assert_eq!(sel.selected[0].txid, mined_t1_txid);
}
