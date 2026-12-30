// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Deterministic pass/fail BEEF & AtomicBEEF conformance fixtures built directly
//! from `handcash-bitcoin` (mirroring `beef.rs` unit tests) for SDK verification
//! and third-party developer testing without spending real satoshis.

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use handcash_bitcoin::beef::Beef;
use handcash_bitcoin::bump::{Bump, BumpLeaf};
use handcash_bitcoin::header::{genesis_header, BlockHeader, Network};
use handcash_bitcoin::signer::{
    p2pkh_locking_script_from_pubkey, sign_p2pkh_input, SIGHASH_ALL, SIGHASH_ALL_FORKID,
};
use handcash_bitcoin::tx::{Transaction, TxInput, TxOutput};
use handcash_primitives::encoding::decode_hex;
use handcash_primitives::keys::SecretKeyBytes;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SampleBeefFixture {
    pub id: String,
    pub description: String,
    pub expected_valid: bool,
    pub expected_error_code: Option<String>,
    pub subject_txid: Option<String>,
    pub network: String,
    pub headers: Vec<BlockHeader>,
    pub beef_base64: String,
    pub expected_mined_height: Option<u64>,
}

fn mainnet_genesis_coinbase_tx() -> Transaction {
    let script_sig = decode_hex(
        "04ffff001d0104455468652054696d65732030332f4a616e2f32303039204368616e63656c6c6f72206f6e206272696e6b206f66207365636f6e64206261696c6f757420666f722062616e6b73",
    )
    .expect("valid genesis scriptSig");
    let script_pubkey = decode_hex(
        "4104678afdb0fe5548271967f1a67130b7105cd6a828e03909a67962e0ea1f61deb649f6bc3f4cef38c4f35504e51ec112de5c384df7ba0b8d578a4c702b6bf11d5fac",
    )
    .expect("valid genesis scriptPubKey");
    Transaction {
        version: 1,
        inputs: vec![TxInput {
            prev_txid: "00".repeat(32),
            prev_vout: 0xffff_ffff,
            unlocking_script: script_sig,
            sequence: 0xffff_ffff,
        }],
        outputs: vec![TxOutput {
            satoshis: 5_000_000_000,
            locking_script: script_pubkey,
        }],
        lock_time: 0,
    }
}

fn make_single_tx_bump(tx: &Transaction, block_height: u64) -> Bump {
    let txid_internal = tx.txid_internal_bytes().expect("txid");
    Bump {
        block_height,
        path: vec![vec![BumpLeaf {
            offset: 0,
            hash: Some(txid_internal),
            txid: true,
            duplicate: false,
        }]],
    }
}

pub fn generate_sample_fixtures() -> Vec<SampleBeefFixture> {
    let genesis = genesis_header(Network::Mainnet);
    let coinbase = mainnet_genesis_coinbase_tx();
    let coinbase_txid = coinbase.txid_hex().expect("coinbase txid");

    let key = SecretKeyBytes::from_bytes([0x11; 32]).expect("key");
    let wrong_key = SecretKeyBytes::from_bytes([0x22; 32]).expect("wrong key");
    let p2pkh_lock = p2pkh_locking_script_from_pubkey(&key.public_key_compressed().expect("pk"));

    // Unconfirmed child spending genesis coinbase -> P2PKH 50,000 sats.
    let child = Transaction {
        version: 1,
        inputs: vec![TxInput {
            prev_txid: coinbase_txid.clone(),
            prev_vout: 0,
            unlocking_script: vec![0x51],
            sequence: 0xffff_ffff,
        }],
        outputs: vec![TxOutput {
            satoshis: 50_000,
            locking_script: p2pkh_lock.clone(),
        }],
        lock_time: 0,
    };
    let child_txid = child.txid_hex().expect("child txid");

    // Valid grandchild spending child.0 (P2PKH) with mandatory BIP-143 SIGHASH_ALL_FORKID.
    let mut grandchild = Transaction {
        version: 1,
        inputs: vec![TxInput {
            prev_txid: child_txid.clone(),
            prev_vout: 0,
            unlocking_script: Vec::new(),
            sequence: 0xffff_ffff,
        }],
        outputs: vec![TxOutput {
            satoshis: 49_500,
            locking_script: p2pkh_lock.clone(),
        }],
        lock_time: 0,
    };
    sign_p2pkh_input(&mut grandchild, 0, &key, &p2pkh_lock, 50_000, SIGHASH_ALL_FORKID)
        .expect("sign grandchild");
    let gc_txid = grandchild.txid_hex().expect("grandchild txid");

    let mut base_beef = Beef::default();
    base_beef
        .merge_raw_tx(&coinbase.to_bytes().expect("coinbase bytes"))
        .expect("merge coinbase");
    base_beef.bumps.push(make_single_tx_bump(&coinbase, 0));
    base_beef
        .merge_raw_tx(&child.to_bytes().expect("child bytes"))
        .expect("merge child");
    base_beef
        .merge_raw_tx(&grandchild.to_bytes().expect("grandchild bytes"))
        .expect("merge grandchild");
    base_beef.link_matching_bumps();

    let valid_atomic = base_beef.to_atomic_bytes(&gc_txid).expect("valid atomic");
    let valid_mined = base_beef.to_atomic_bytes(&coinbase_txid).expect("valid mined");
    let non_atomic_bytes = base_beef.to_bytes().expect("non-atomic");

    // Missing parent tx
    let mut missing_parent = Beef::from_bytes(&valid_atomic).expect("parse");
    missing_parent.txs.remove(&child_txid);
    let missing_parent_bytes = missing_parent.to_atomic_bytes(&gc_txid).expect("missing parent");

    // txid-only stub parent
    let mut stub_parent = Beef::from_bytes(&valid_atomic).expect("parse");
    if let Some(entry) = stub_parent.txs.get_mut(&child_txid) {
        entry.tx = None;
        entry.is_txid_only = true;
    }
    let stub_parent_bytes = stub_parent.to_atomic_bytes(&gc_txid).expect("stub parent");

    // Missing verified header (BUMP points to unknown height 123456)
    let mut missing_hdr = Beef::from_bytes(&valid_atomic).expect("parse");
    missing_hdr.bumps[0].block_height = 123_456;
    let missing_hdr_bytes = missing_hdr.to_atomic_bytes(&gc_txid).expect("missing hdr");

    // Wrong Merkle root BUMP at height 0
    let mut wrong_root = Beef::default();
    wrong_root
        .merge_raw_tx(&child.to_bytes().expect("child bytes"))
        .expect("merge child");
    wrong_root.bumps.push(make_single_tx_bump(&child, 0));
    wrong_root.link_matching_bumps();
    let wrong_root_bytes = wrong_root.to_atomic_bytes(&child_txid).expect("wrong root");

    // Bad P2PKH signature (wrong key)
    let mut bad_sig_gc = grandchild.clone();
    sign_p2pkh_input(&mut bad_sig_gc, 0, &wrong_key, &p2pkh_lock, 50_000, SIGHASH_ALL_FORKID)
        .expect("sign wrong");
    let bad_sig_id = bad_sig_gc.txid_hex().expect("bad sig txid");
    let mut bad_sig_beef = base_beef.clone();
    bad_sig_beef
        .merge_raw_tx(&bad_sig_gc.to_bytes().expect("bytes"))
        .expect("merge");
    let bad_sig_bytes = bad_sig_beef.to_atomic_bytes(&bad_sig_id).expect("bad sig atomic");

    // Missing SIGHASH_FORKID
    let mut no_forkid_gc = grandchild.clone();
    let sig_len = no_forkid_gc.inputs[0].unlocking_script[0] as usize;
    no_forkid_gc.inputs[0].unlocking_script[sig_len] = SIGHASH_ALL as u8;
    let no_forkid_id = no_forkid_gc.txid_hex().expect("no forkid txid");
    let mut no_forkid_beef = base_beef.clone();
    no_forkid_beef
        .merge_raw_tx(&no_forkid_gc.to_bytes().expect("bytes"))
        .expect("merge");
    let no_forkid_bytes = no_forkid_beef.to_atomic_bytes(&no_forkid_id).expect("no forkid atomic");

    // Value inflation (outputs > inputs)
    let mut inflated = Transaction {
        version: 1,
        inputs: vec![TxInput {
            prev_txid: child_txid.clone(),
            prev_vout: 0,
            unlocking_script: Vec::new(),
            sequence: 0xffff_ffff,
        }],
        outputs: vec![TxOutput {
            satoshis: 60_000,
            locking_script: p2pkh_lock.clone(),
        }],
        lock_time: 0,
    };
    sign_p2pkh_input(&mut inflated, 0, &key, &p2pkh_lock, 50_000, SIGHASH_ALL_FORKID)
        .expect("sign inflated");
    let inflated_id = inflated.txid_hex().expect("inflated txid");
    let mut inflated_beef = base_beef.clone();
    inflated_beef
        .merge_raw_tx(&inflated.to_bytes().expect("bytes"))
        .expect("merge");
    let inflated_bytes = inflated_beef.to_atomic_bytes(&inflated_id).expect("inflated atomic");

    // Non-final unconfirmed tx (BRC-67 lockTime >= 500_000_000 with non-final sequence)
    let mut non_final = Transaction {
        version: 1,
        inputs: vec![TxInput {
            prev_txid: child_txid.clone(),
            prev_vout: 0,
            unlocking_script: Vec::new(),
            sequence: 0xffff_fffe,
        }],
        outputs: vec![TxOutput {
            satoshis: 49_500,
            locking_script: p2pkh_lock.clone(),
        }],
        lock_time: 1_900_000_000,
    };
    sign_p2pkh_input(&mut non_final, 0, &key, &p2pkh_lock, 50_000, SIGHASH_ALL_FORKID)
        .expect("sign non_final");
    let non_final_id = non_final.txid_hex().expect("non_final txid");
    let mut non_final_beef = base_beef.clone();
    non_final_beef
        .merge_raw_tx(&non_final.to_bytes().expect("bytes"))
        .expect("merge");
    let non_final_bytes = non_final_beef.to_atomic_bytes(&non_final_id).expect("non_final atomic");

    // Trailing garbage bytes
    let mut trailing = valid_atomic.clone();
    trailing.push(0x00);

    vec![
        SampleBeefFixture {
            id: "pass-valid-unconfirmed-atomic-beef".into(),
            description: "Valid 2-hop unconfirmed AtomicBEEF anchored to genesis BUMP with valid BIP-143 SIGHASH_FORKID P2PKH sig".into(),
            expected_valid: true,
            expected_error_code: None,
            subject_txid: Some(gc_txid.clone()),
            network: "mainnet".into(),
            headers: vec![genesis.clone()],
            beef_base64: BASE64.encode(&valid_atomic),
            expected_mined_height: None,
        },
        SampleBeefFixture {
            id: "pass-valid-mined-coinbase".into(),
            description: "Valid mined AtomicBEEF verified directly by genesis BUMP at height 0".into(),
            expected_valid: true,
            expected_error_code: None,
            subject_txid: Some(coinbase_txid.clone()),
            network: "mainnet".into(),
            headers: vec![genesis.clone()],
            beef_base64: BASE64.encode(&valid_mined),
            expected_mined_height: Some(0),
        },
        SampleBeefFixture {
            id: "fail-non-atomic-missing-subject".into(),
            description: "Non-atomic BEEF without an explicit subjectTxid must fail closed".into(),
            expected_valid: false,
            expected_error_code: Some("SUBJECT_MISMATCH".into()),
            subject_txid: None,
            network: "mainnet".into(),
            headers: vec![genesis.clone()],
            beef_base64: BASE64.encode(&non_atomic_bytes),
            expected_mined_height: None,
        },
        SampleBeefFixture {
            id: "fail-subject-mismatch".into(),
            description: "AtomicBEEF whose atomic subject disagrees with expected subjectTxid".into(),
            expected_valid: false,
            expected_error_code: Some("SUBJECT_MISMATCH".into()),
            subject_txid: Some(child_txid.clone()),
            network: "mainnet".into(),
            headers: vec![genesis.clone()],
            beef_base64: BASE64.encode(&valid_atomic),
            expected_mined_height: None,
        },
        SampleBeefFixture {
            id: "fail-missing-parent".into(),
            description: "AtomicBEEF missing an unproven parent transaction body".into(),
            expected_valid: false,
            expected_error_code: Some("INCOMPLETE_ANCESTRY".into()),
            subject_txid: Some(gc_txid.clone()),
            network: "mainnet".into(),
            headers: vec![genesis.clone()],
            beef_base64: BASE64.encode(&missing_parent_bytes),
            expected_mined_height: None,
        },
        SampleBeefFixture {
            id: "fail-txid-only-stub".into(),
            description: "AtomicBEEF containing a txid-only stub parent instead of a full tx body".into(),
            expected_valid: false,
            expected_error_code: Some("INCOMPLETE_ANCESTRY".into()),
            subject_txid: Some(gc_txid.clone()),
            network: "mainnet".into(),
            headers: vec![genesis.clone()],
            beef_base64: BASE64.encode(&stub_parent_bytes),
            expected_mined_height: None,
        },
        SampleBeefFixture {
            id: "fail-missing-verified-header".into(),
            description: "BUMP references block height 123456 with no verified header in chain".into(),
            expected_valid: false,
            expected_error_code: Some("MISSING_VERIFIED_HEADER".into()),
            subject_txid: Some(gc_txid.clone()),
            network: "mainnet".into(),
            headers: vec![genesis.clone()],
            beef_base64: BASE64.encode(&missing_hdr_bytes),
            expected_mined_height: None,
        },
        SampleBeefFixture {
            id: "fail-invalid-bump-merkle-proof".into(),
            description: "BUMP merkle root does not match verified block header at height 0".into(),
            expected_valid: false,
            expected_error_code: Some("INVALID_BUMP_MERKLE_PROOF".into()),
            subject_txid: Some(child_txid),
            network: "mainnet".into(),
            headers: vec![genesis.clone()],
            beef_base64: BASE64.encode(&wrong_root_bytes),
            expected_mined_height: None,
        },
        SampleBeefFixture {
            id: "fail-invalid-signature".into(),
            description: "P2PKH input signed with the wrong private key".into(),
            expected_valid: false,
            expected_error_code: Some("INVALID_SIGNATURE".into()),
            subject_txid: Some(bad_sig_id),
            network: "mainnet".into(),
            headers: vec![genesis.clone()],
            beef_base64: BASE64.encode(&bad_sig_bytes),
            expected_mined_height: None,
        },
        SampleBeefFixture {
            id: "fail-missing-sighash-forkid".into(),
            description: "P2PKH signature stripped of mandatory BSV SIGHASH_FORKID flag".into(),
            expected_valid: false,
            expected_error_code: Some("INVALID_SIGNATURE".into()),
            subject_txid: Some(no_forkid_id),
            network: "mainnet".into(),
            headers: vec![genesis.clone()],
            beef_base64: BASE64.encode(&no_forkid_bytes),
            expected_mined_height: None,
        },
        SampleBeefFixture {
            id: "fail-value-inflation".into(),
            description: "Unproven transaction outputs (60,000) exceed input value (50,000)".into(),
            expected_valid: false,
            expected_error_code: Some("INVALID_VALUE_CONSERVATION".into()),
            subject_txid: Some(inflated_id),
            network: "mainnet".into(),
            headers: vec![genesis.clone()],
            beef_base64: BASE64.encode(&inflated_bytes),
            expected_mined_height: None,
        },
        SampleBeefFixture {
            id: "fail-tx-not-final".into(),
            description: "Unconfirmed transaction has non-final BRC-67 lockTime and sequence".into(),
            expected_valid: false,
            expected_error_code: Some("TX_NOT_FINAL".into()),
            subject_txid: Some(non_final_id),
            network: "mainnet".into(),
            headers: vec![genesis.clone()],
            beef_base64: BASE64.encode(&non_final_bytes),
            expected_mined_height: None,
        },
        SampleBeefFixture {
            id: "fail-trailing-bytes".into(),
            description: "AtomicBEEF payload contains unexpected trailing byte".into(),
            expected_valid: false,
            expected_error_code: Some("BEEF_PARSE_ERROR".into()),
            subject_txid: Some(gc_txid),
            network: "mainnet".into(),
            headers: vec![genesis],
            beef_base64: BASE64.encode(&trailing),
            expected_mined_height: None,
        },
    ]
}
