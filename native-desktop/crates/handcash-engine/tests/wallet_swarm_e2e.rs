// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! True multi-wallet end-to-end swarm simulation over real `WalletEngine` instances.
//!
//! Each tester wallet runs its own SQLite WAL `AccountStore`, `VaultMaster`, `KeyDeriver`,
//! and BRC-265 `UnexposedBillRoot`. Wallets transact with each other using real BRC-29
//! derived P2PKH outputs, real `send_bsv` signing, real `AtomicBEEF` emission/parsing,
//! periodic multi-recipient batch sends, periodic `run_inbox_sweep_pass` sweeps from
//! `TIER_1` BRC-29 inbox UTXOs into `TIER_0` denominated `vault_bills`, and adversarial
//! insufficient-balance send attempts.

use handcash_bitcoin::beef::Beef;
use handcash_bitcoin::signer::p2pkh_locking_script_from_pubkey;
use handcash_bitcoin::tx::{Transaction, TxInput, TxOutput};
use handcash_engine::bills::BillPolicy;
use handcash_engine::send::{SendBsvRequest, SendOutputSpec, BRC29_PROTOCOL, DEFAULT_SAT_PER_KB};
use handcash_engine::WalletEngine;
use handcash_primitives::keys::{Counterparty, KeyDeriver, VaultMaster};
use handcash_storage::{UtxoRecord, UtxoState};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

const SWARM_SIZE: usize = 8;
const ROUNDS: usize = 120;
const INITIAL_BILLS: [u64; 4] = [50_000, 100_000, 200_000, 500_000];
const DUST_FLOOR_SATS: u64 = 546;

struct SplitMix64(u64);

impl SplitMix64 {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn range(&mut self, upper: usize) -> usize {
        (self.next_u64() as usize) % upper
    }
}

struct TesterWallet {
    name: String,
    account_id: String,
    generation: u64,
    identity_key_hex: String,
    dir: PathBuf,
    engine: Arc<WalletEngine>,
    deriver: KeyDeriver,
    bill_root: handcash_primitives::keys::UnexposedBillRoot,
}

impl TesterWallet {
    fn balance(&self) -> (u64, u64, u64) {
        let b = self
            .engine
            .runtime_handle()
            .block_on(self.engine.read_balance(&self.account_id, self.generation))
            .expect("read_balance");
        (b.spendable_sats, b.pending_change_sats, b.spendable_utxo_count)
    }

    fn total_sats(&self) -> u64 {
        let (spendable, pending, _) = self.balance();
        spendable + pending
    }

    fn spendable_sats(&self) -> u64 {
        self.balance().0
    }
}

impl Drop for TesterWallet {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn temp_dir(label: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "hc-swarm-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn seed_initial_bills(wallet: &TesterWallet, seed_byte: u8) -> (Vec<(String, u64)>, u64) {
    let total_seed: u64 = INITIAL_BILLS.iter().copied().sum();
    let tpl = wallet
        .engine
        .issue_denominated_receive_template(&wallet.account_id, wallet.generation, total_seed, None)
        .expect("issue_denominated_receive_template");
    let mut outputs = Vec::with_capacity(tpl.outputs.len());
    let mut meta = Vec::with_capacity(tpl.outputs.len());
    for o in tpl.outputs.into_iter() {
        let _ = wallet.engine.record_incoming_key_funding(
            &wallet.account_id,
            wallet.generation,
            &o.pub_key_hash,
            "tier0_self_hash_locked",
            "unexposed_self",
            None,
            None,
        );
        let key_rec = wallet
            .engine
            .get_spending_key(&wallet.account_id, wallet.generation, &o.pub_key_hash)
            .unwrap()
            .expect("spending key registered by template");
        let deriv_idx = key_rec.derivation_index.expect("receive_bills derivation_index");
        let deriv = serde_json::json!({
            "type": "brc265_bill",
            "role": "receive_bills",
            "accountIndex": 0,
            "index": deriv_idx,
            "denominationSats": o.satoshis,
        })
        .to_string();
        outputs.push(TxOutput {
            satoshis: o.satoshis,
            locking_script: o.locking_script,
        });
        meta.push((o.satoshis, deriv));
    }

    let tx = Transaction {
        version: 1,
        inputs: vec![TxInput {
            prev_txid: format!("{:02x}", seed_byte).repeat(32),
            prev_vout: 0,
            unlocking_script: vec![0x51],
            sequence: 0xffff_ffff,
        }],
        outputs: outputs.clone(),
        lock_time: 0,
    };
    let raw = tx.to_bytes().unwrap();
    let mut beef = Beef::default();
    let txid = beef.merge_raw_tx(&raw).unwrap();
    let rt = wallet.engine.runtime_handle();
    rt.block_on(wallet.engine.upsert_tx_blob(
        &wallet.account_id,
        wallet.generation,
        txid.clone(),
        "raw_tx".into(),
        raw,
    ))
    .unwrap();

    let mut live_outpoints = Vec::new();
    let mut total = 0u64;
    for (vout, (out, (denom, deriv))) in outputs.into_iter().zip(meta).enumerate() {
        let op = format!("{txid}.{vout}");
        let rec = UtxoRecord {
            outpoint: op.clone(),
            txid: txid.clone(),
            vout: vout as u32,
            satoshis: denom,
            basket: "default".into(),
            state: UtxoState::Spendable,
            is_change: true,
            derivation_json: Some(deriv),
            script_blob_hash: None,
            spent_by_txid: None,
        };
        rt.block_on(wallet.engine.upsert_utxo_with_script(
            &wallet.account_id,
            wallet.generation,
            rec,
            Some(out.locking_script),
        ))
        .unwrap();
        live_outpoints.push((op, denom));
        total += denom;
    }
    (live_outpoints, total)
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let mut i = 0;
    while i < input.len() {
        let b0 = input[i] as u32;
        let b1 = if i + 1 < input.len() { input[i + 1] as u32 } else { 0 };
        let b2 = if i + 2 < input.len() { input[i + 2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(if i + 1 < input.len() { TABLE[((n >> 6) & 0x3f) as usize] as char } else { '=' });
        out.push(if i + 2 < input.len() { TABLE[(n & 0x3f) as usize] as char } else { '=' });
        i += 3;
    }
    out
}

fn derive_brc29_payment_output(
    sender: &TesterWallet,
    recipient: &TesterWallet,
    round: usize,
    out_idx: usize,
) -> (Vec<u8>, String) {
    let prefix = encode_base64(format!("swarm-r{round}").as_bytes());
    let suffix = encode_base64(format!("out-{out_idx}").as_bytes());
    let key_id = format!("{prefix} {suffix}");
    let pubkey = sender
        .deriver
        .derive_public_key(
            BRC29_PROTOCOL,
            &key_id,
            Counterparty::PublicKeyHex(recipient.identity_key_hex.clone()),
            false,
        )
        .expect("derive BRC-29 payment pubkey");
    let script = p2pkh_locking_script_from_pubkey(&pubkey);
    let deriv_json = serde_json::json!({
        "protocol": "wallet payment",
        "derivationPrefix": prefix,
        "derivationSuffix": suffix,
        "senderIdentityKey": sender.identity_key_hex,
    })
    .to_string();
    (script, deriv_json)
}

fn deliver_incoming_utxo(
    recipient: &TesterWallet,
    txid: &str,
    vout: u32,
    satoshis: u64,
    locking_script: Vec<u8>,
    raw_tx: Vec<u8>,
    derivation_json: String,
) {
    let rt = recipient.engine.runtime_handle();
    rt.block_on(recipient.engine.upsert_tx_blob(
        &recipient.account_id,
        recipient.generation,
        txid.to_string(),
        "raw_tx".into(),
        raw_tx,
    ))
    .unwrap();
    let rec = UtxoRecord {
        outpoint: format!("{txid}.{vout}"),
        txid: txid.to_string(),
        vout,
        satoshis,
        basket: "default".into(),
        state: UtxoState::Spendable,
        is_change: true,
        derivation_json: Some(derivation_json),
        script_blob_hash: None,
        spent_by_txid: None,
    };
    rt.block_on(recipient.engine.upsert_utxo_with_script(
        &recipient.account_id,
        recipient.generation,
        rec,
        Some(locking_script),
    ))
    .unwrap();
}

/// Checks one signed tx against the live set and returns its exact fee.
/// Every input must be a tracked live output: an untracked input would hide sats
/// and make the conservation check vacuous.
fn record_tx(
    tx: &Transaction,
    txid: &str,
    spent_outpoints: &mut HashSet<String>,
    live_mempool: &mut HashMap<String, u64>,
    track_live_outputs: bool,
) -> u64 {
    let mut in_sum = 0u64;
    let mut untracked = Vec::new();
    for inp in &tx.inputs {
        let op = format!("{}.{}", inp.prev_txid, inp.prev_vout);
        assert!(
            spent_outpoints.insert(op.clone()),
            "DOUBLE SPEND detected in swarm simulation for outpoint {op} by tx {txid}"
        );
        match live_mempool.remove(&op) {
            Some(prev_sats) => in_sum += prev_sats,
            None => untracked.push(op),
        }
    }
    assert!(untracked.is_empty(), "tx {txid} spends untracked inputs: {untracked:?}");

    let out_sum: u64 = tx.outputs.iter().map(|o| o.satoshis).sum();
    assert!(
        in_sum >= out_sum,
        "tx {txid} creates sats out of thin air: in={in_sum} out={out_sum}"
    );

    if track_live_outputs {
        for (vout, out) in tx.outputs.iter().enumerate() {
            live_mempool.insert(format!("{txid}.{vout}"), out.satoshis);
        }
    }
    in_sum - out_sum
}

fn verify_and_record_chain_tx(
    atomic_beef: &[u8],
    txid: &str,
    expected_fee: u64,
    spent_outpoints: &mut HashSet<String>,
    live_mempool: &mut HashMap<String, u64>,
    track_live_outputs: bool,
) -> (Transaction, Vec<u8>) {
    let beef = Beef::from_bytes(atomic_beef).expect("valid AtomicBEEF");
    let tx = beef
        .find_tx(txid)
        .expect("signed tx must be present in AtomicBEEF")
        .clone();
    let raw = tx.to_bytes().expect("serialize tx");

    let actual_fee = record_tx(&tx, txid, spent_outpoints, live_mempool, track_live_outputs);
    assert_eq!(
        actual_fee, expected_fee,
        "tx {txid} fee mismatch: actual={actual_fee} reported={expected_fee}"
    );
    (tx, raw)
}

#[test]
fn wallet_swarm_e2e_conservation_brc29_and_sweeps() {
    let names = ["alice", "bob", "carol", "dave", "eve", "frank", "grace", "heidi"];
    assert_eq!(names.len(), SWARM_SIZE);

    let mut wallets = Vec::with_capacity(SWARM_SIZE);
    let mut spent_outpoints: HashSet<String> = HashSet::new();
    let mut live_mempool: HashMap<String, u64> = HashMap::new();
    let mut initial_supply = 0u64;

    for (i, name) in names.iter().enumerate() {
        let dir = temp_dir(name);
        let engine = WalletEngine::open(&dir, true).expect("open WalletEngine");
        let mut entropy = [0u8; 32];
        entropy[0] = (i as u8) + 1;
        entropy[1] = 0x5a;
        let master = VaultMaster::from_brc157_entropy(&entropy).unwrap();
        let sk = master.account_private_key(0).unwrap();
        let ik = sk.public_key_hex().unwrap();
        let deriver = KeyDeriver::new(sk);
        let bill_root = master.unexposed_bill_root(0).unwrap();
        let account_id = format!("swarm:{name}:{ik}");
        let act = engine.activate_account(&account_id).unwrap();
        engine
            .set_active_keys(&account_id, act.generation, deriver.clone(), bill_root.clone())
            .unwrap();
        engine.record_holding_checked_for(&account_id, act.generation, 1_000);

        let wallet = TesterWallet {
            name: (*name).to_string(),
            account_id,
            generation: act.generation,
            identity_key_hex: ik,
            dir,
            engine,
            deriver,
            bill_root,
        };
        let (ops, total) = seed_initial_bills(&wallet, 0x10 + i as u8);
        for (op, sats) in ops {
            live_mempool.insert(op, sats);
        }
        initial_supply += total;
        wallets.push(wallet);
    }

    let mut rng = SplitMix64(0x2026_1221_5EED_0001);
    let mut total_fees_paid = 0u64;
    let mut p2p_txs_committed = 0usize;
    let mut batch_txs_committed = 0usize;
    let mut sweeps_executed = 0usize;
    let mut sweep_fees_paid = 0u64;
    let mut adversarial_rejects = 0usize;
    let policy = BillPolicy::default();

    for round in 0..ROUNDS {
        // 1. Periodic adversarial insufficient-balance check: must fail cleanly with zero drift.
        if round > 0 && round % 15 == 0 {
            let idx = rng.range(SWARM_SIZE);
            let victim = &wallets[idx];
            let (pre_spend, pre_pend, pre_utxos) = victim.balance();
            let target_idx = (idx + 1) % SWARM_SIZE;
            let (dest_script, _) = derive_brc29_payment_output(victim, &wallets[target_idx], round, 99);
            let res = victim.engine.runtime_handle().block_on(victim.engine.send_bsv(
                SendBsvRequest {
                    account_id: victim.account_id.clone(),
                    generation: victim.generation,
                    outputs: vec![SendOutputSpec {
                        locking_script: dest_script,
                        satoshis: pre_spend.saturating_add(1_000_000),
                    }],
                    description: format!("adversarial-overdraft-r{round}"),
                    counterparty: Some(wallets[target_idx].identity_key_hex.clone()),
                    app_origin: None,
                    sat_per_kb: DEFAULT_SAT_PER_KB,
                    broadcast: false,
                    extra_inputs: Vec::new(),
                    extra_new_outputs: Vec::new(),
                    tx_type: None,
                    mark_items_dirty: false,
                },
                &victim.deriver,
            ));
            assert!(res.is_err(), "overdraft send must fail");
            let (post_spend, post_pend, post_utxos) = victim.balance();
            assert_eq!(pre_spend, post_spend, "failed send must not alter spendable balance");
            assert_eq!(pre_pend, post_pend, "failed send must not alter pending balance");
            assert_eq!(pre_utxos, post_utxos, "failed send must not lock or drop UTXOs");
            adversarial_rejects += 1;
        }

        // 2. Periodic real BRC-264/265 inbox sweep from TIER_1 BRC-29 payments into TIER_0 vault_bills.
        if round > 0 && round % 12 == 0 {
            let target_idx = (round / 12) % SWARM_SIZE;
            let w = &wallets[target_idx];
            let pre = w.total_sats();
            let summary = w
                .engine
                .runtime_handle()
                .block_on(w.engine.run_inbox_sweep_pass(
                    &w.account_id,
                    w.generation,
                    &w.deriver,
                    &w.bill_root,
                    &policy,
                    DEFAULT_SAT_PER_KB,
                    false,
                ))
                .expect("run_inbox_sweep_pass");
            let post = w.total_sats();
            assert!(post <= pre, "sweep must never mint satoshis");
            if !summary.swept_txids.is_empty() {
                let fee = pre - post;
                assert!(fee > 0, "non-empty sweep must pay a real fee");
                // Record each sweep tx so its inputs and bill outputs join the live set;
                // otherwise later spends of swept bills look like they mint sats.
                let mut recorded_fee = 0u64;
                for sweep_txid in &summary.swept_txids {
                    let (kind, raw) = w
                        .engine
                        .get_tx_source_bytes(&w.account_id, w.generation, sweep_txid)
                        .expect("read sweep tx source")
                        .expect("sweep tx source persisted");
                    let sweep_tx = if kind == "beef" {
                        Beef::from_bytes(&raw)
                            .expect("sweep BEEF")
                            .find_tx(sweep_txid)
                            .expect("sweep tx present in BEEF")
                            .clone()
                    } else {
                        Transaction::from_bytes(&raw).expect("sweep raw tx")
                    };
                    recorded_fee += record_tx(
                        &sweep_tx,
                        sweep_txid,
                        &mut spent_outpoints,
                        &mut live_mempool,
                        true,
                    );
                }
                assert_eq!(recorded_fee, fee, "sweep fee mismatch at round {round}");
                sweep_fees_paid += fee;
                total_fees_paid += fee;
                sweeps_executed += summary.swept_txids.len();
            }
            // Global conservation invariant after every sweep.
            let global_live: u64 = wallets.iter().map(|wal| wal.total_sats()).sum();
            assert_eq!(
                global_live + total_fees_paid,
                initial_supply,
                "global satoshi conservation broken after sweep at round {round} ({})",
                w.name
            );
            continue;
        }

        // 3. Pick a sender with enough balance for a real P2P payment.
        let sender_idx = rng.range(SWARM_SIZE);
        let sender = &wallets[sender_idx];
        let sender_bal = sender.spendable_sats();
        if sender_bal < 20_000 {
            continue;
        }

        // Every 7th round, do a multi-recipient batch send paying 2 distinct peers.
        if round % 7 == 0 && sender_bal >= 40_000 {
            let r1_idx = (sender_idx + 1 + rng.range(SWARM_SIZE - 1)) % SWARM_SIZE;
            let mut r2_idx = (sender_idx + 1 + rng.range(SWARM_SIZE - 1)) % SWARM_SIZE;
            if r2_idx == r1_idx {
                r2_idx = (r2_idx + 1) % SWARM_SIZE;
                if r2_idx == sender_idx {
                    r2_idx = (r2_idx + 1) % SWARM_SIZE;
                }
            }
            let amt1 = 2_000 + (rng.next_u64() % 12_000);
            let amt2 = 2_000 + (rng.next_u64() % 12_000);
            let (s1, d1) = derive_brc29_payment_output(sender, &wallets[r1_idx], round, 0);
            let (s2, d2) = derive_brc29_payment_output(sender, &wallets[r2_idx], round, 1);

            let pre_sender = sender.total_sats();
            let res = sender
                .engine
                .runtime_handle()
                .block_on(sender.engine.send_bsv(
                    SendBsvRequest {
                        account_id: sender.account_id.clone(),
                        generation: sender.generation,
                        outputs: vec![
                            SendOutputSpec { locking_script: s1.clone(), satoshis: amt1 },
                            SendOutputSpec { locking_script: s2.clone(), satoshis: amt2 },
                        ],
                        description: format!("swarm-batch-r{round}"),
                        counterparty: None,
                        app_origin: None,
                        sat_per_kb: DEFAULT_SAT_PER_KB,
                        broadcast: false,
                        extra_inputs: Vec::new(),
                        extra_new_outputs: Vec::new(),
                        tx_type: None,
                        mark_items_dirty: false,
                    },
                    &sender.deriver,
                ))
                .expect("batch send_bsv");
            if let Some(ch) = res.change_sats {
                assert!(ch >= DUST_FLOOR_SATS, "emitted sub-dust change {ch} sats in batch tx");
            }
            let (tx, raw) = verify_and_record_chain_tx(
                &res.atomic_beef,
                &res.txid,
                res.fee_sats,
                &mut spent_outpoints,
                &mut live_mempool,
                true,
            );
            let v1 = tx
                .outputs
                .iter()
                .position(|o| o.locking_script == s1 && o.satoshis == amt1)
                .expect("recipient 1 output in batch tx");
            let v2 = tx
                .outputs
                .iter()
                .position(|o| o.locking_script == s2 && o.satoshis == amt2)
                .expect("recipient 2 output in batch tx");
            deliver_incoming_utxo(&wallets[r1_idx], &res.txid, v1 as u32, amt1, s1, raw.clone(), d1);
            deliver_incoming_utxo(&wallets[r2_idx], &res.txid, v2 as u32, amt2, s2, raw, d2);

            total_fees_paid += res.fee_sats;
            batch_txs_committed += 1;
            let post_sender = sender.total_sats();
            assert_eq!(
                pre_sender - post_sender,
                amt1 + amt2 + res.fee_sats,
                "sender delta mismatch in batch round {round}"
            );
        } else {
            let recip_idx = (sender_idx + 1 + rng.range(SWARM_SIZE - 1)) % SWARM_SIZE;
            let max_amt = (sender_bal / 4).clamp(1_000, 45_000);
            let amount = 1_000 + (rng.next_u64() % max_amt);
            let (dest_script, deriv_json) =
                derive_brc29_payment_output(sender, &wallets[recip_idx], round, 0);

            let pre_sender = sender.total_sats();
            let res = sender
                .engine
                .runtime_handle()
                .block_on(sender.engine.send_bsv(
                    SendBsvRequest {
                        account_id: sender.account_id.clone(),
                        generation: sender.generation,
                        outputs: vec![SendOutputSpec {
                            locking_script: dest_script.clone(),
                            satoshis: amount,
                        }],
                        description: format!("swarm-p2p-r{round}"),
                        counterparty: Some(wallets[recip_idx].identity_key_hex.clone()),
                        app_origin: None,
                        sat_per_kb: DEFAULT_SAT_PER_KB,
                        broadcast: false,
                        extra_inputs: Vec::new(),
                        extra_new_outputs: Vec::new(),
                        tx_type: None,
                        mark_items_dirty: false,
                    },
                    &sender.deriver,
                ))
                .expect("p2p send_bsv");
            if let Some(ch) = res.change_sats {
                assert!(ch >= DUST_FLOOR_SATS, "emitted sub-dust change {ch} sats in p2p tx");
            }
            let (tx, raw) = verify_and_record_chain_tx(
                &res.atomic_beef,
                &res.txid,
                res.fee_sats,
                &mut spent_outpoints,
                &mut live_mempool,
                true,
            );
            let vout = tx
                .outputs
                .iter()
                .position(|o| o.locking_script == dest_script && o.satoshis == amount)
                .expect("recipient output must exist in signed tx");
            deliver_incoming_utxo(
                &wallets[recip_idx],
                &res.txid,
                vout as u32,
                amount,
                dest_script,
                raw,
                deriv_json,
            );

            total_fees_paid += res.fee_sats;
            p2p_txs_committed += 1;
            let post_sender = sender.total_sats();
            assert_eq!(
                pre_sender - post_sender,
                amount + res.fee_sats,
                "sender delta mismatch in p2p round {round}"
            );
        }

        let global_live: u64 = wallets.iter().map(|w| w.total_sats()).sum();
        assert_eq!(
            global_live + total_fees_paid,
            initial_supply,
            "global satoshi conservation broken at round {round}"
        );
    }

    let final_spendable: u64 = wallets.iter().map(|w| w.balance().0).sum();
    let total_pending: u64 = wallets.iter().map(|w| w.balance().1).sum();
    let final_live = final_spendable + total_pending;
    assert_eq!(final_live + total_fees_paid, initial_supply);
    assert!(p2p_txs_committed >= 80, "expected substantial P2P traffic, got {p2p_txs_committed}");
    assert!(batch_txs_committed >= 10, "expected batch sends, got {batch_txs_committed}");
    assert!(adversarial_rejects >= 5, "expected adversarial overdraft rejects, got {adversarial_rejects}");

    eprintln!(
        "wallet_swarm_e2e OK: wallets={SWARM_SIZE} rounds={ROUNDS} p2p={p2p_txs_committed} \
         batch={batch_txs_committed} sweeps={sweeps_executed} sweep_fees={sweep_fees_paid} \
         adv_rejects={adversarial_rejects} initial={initial_supply} final_spendable={final_spendable} \
         pending_change={total_pending} fees={total_fees_paid}"
    );
}
