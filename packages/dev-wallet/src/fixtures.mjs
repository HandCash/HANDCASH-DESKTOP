// Copyright HandCash. Licensed under the Apache License, Version 2.0.
// Deterministic pass/fail BEEF & AtomicBEEF conformance fixtures matching
// `native-desktop/crates/handcash-dev-wallet-wasm/src/fixtures.rs` and `beef.rs`.

import { ErrorCode } from './errors.mjs';
import {
  hexToBytes,
  p2pkhLockingScriptFromPubkey,
  publicKeyFromPrivate,
} from './crypto/secp256k1.mjs';
import {
  Beef,
  Bump,
  MAINNET_GENESIS,
  SIGHASH_ALL,
  SIGHASH_ALL_FORKID,
  Transaction,
  signP2pkhInput,
} from './crypto/beef.mjs';

export function mainnetGenesisCoinbaseTx() {
  return new Transaction({
    version: 1,
    inputs: [{
      prevTxid: '00'.repeat(32),
      prevVout: 0xffffffff,
      unlockingScript: hexToBytes('04ffff001d0104455468652054696d65732030332f4a616e2f32303039204368616e63656c6c6f72206f6e206272696e6b206f66207365636f6e64206261696c6f757420666f722062616e6b73'),
      sequence: 0xffffffff,
    }],
    outputs: [{
      satoshis: 5_000_000_000,
      lockingScript: hexToBytes('4104678afdb0fe5548271967f1a67130b7105cd6a828e03909a67962e0ea1f61deb649f6bc3f4cef38c4f35504e51ec112de5c384df7ba0b8d578a4c702b6bf11d5fac'),
    }],
    lockTime: 0,
  });
}

export function makeSingleTxBump(tx, blockHeight) {
  return new Bump({
    blockHeight,
    path: [[{
      offset: 0,
      hash: tx.txidInternalBytes(),
      txid: true,
      duplicate: false,
    }]],
  });
}

export function generateSampleBeefFixtures() {
  const genesis = MAINNET_GENESIS;
  const coinbase = mainnetGenesisCoinbaseTx();
  const coinbaseTxid = coinbase.txidHex();

  const key = Buffer.alloc(32, 0x11);
  const wrongKey = Buffer.alloc(32, 0x22);
  const p2pkhLock = p2pkhLockingScriptFromPubkey(publicKeyFromPrivate(key));

  const child = new Transaction({
    version: 1,
    inputs: [{ prevTxid: coinbaseTxid, prevVout: 0, unlockingScript: Buffer.from([0x51]), sequence: 0xffffffff }],
    outputs: [{ satoshis: 50_000, lockingScript: p2pkhLock }],
    lockTime: 0,
  });
  const childTxid = child.txidHex();

  const grandchild = new Transaction({
    version: 1,
    inputs: [{ prevTxid: childTxid, prevVout: 0, unlockingScript: Buffer.alloc(0), sequence: 0xffffffff }],
    outputs: [{ satoshis: 49_500, lockingScript: p2pkhLock }],
    lockTime: 0,
  });
  signP2pkhInput(grandchild, 0, key, p2pkhLock, 50_000, SIGHASH_ALL_FORKID);
  const gcTxid = grandchild.txidHex();

  const baseBeef = new Beef();
  baseBeef.mergeRawTx(coinbase.toBytes());
  baseBeef.bumps.push(makeSingleTxBump(coinbase, 0));
  baseBeef.mergeRawTx(child.toBytes());
  baseBeef.mergeRawTx(grandchild.toBytes());
  baseBeef.linkMatchingBumps();

  const validAtomic = baseBeef.toAtomicBytes(gcTxid);
  const validMined = baseBeef.toAtomicBytes(coinbaseTxid);
  const nonAtomic = baseBeef.toBytes();

  const missingParent = Beef.fromBytes(validAtomic);
  missingParent.txs.delete(childTxid);
  const missingParentBytes = missingParent.toAtomicBytes(gcTxid);

  const stubParent = Beef.fromBytes(validAtomic);
  stubParent.txs.get(childTxid).tx = null;
  stubParent.txs.get(childTxid).isTxidOnly = true;
  const stubParentBytes = stubParent.toAtomicBytes(gcTxid);

  const missingHdr = Beef.fromBytes(validAtomic);
  missingHdr.bumps[0].blockHeight = 123_456;
  const missingHdrBytes = missingHdr.toAtomicBytes(gcTxid);

  const wrongRoot = new Beef();
  wrongRoot.mergeRawTx(child.toBytes());
  wrongRoot.bumps.push(makeSingleTxBump(child, 0));
  wrongRoot.linkMatchingBumps();
  const wrongRootBytes = wrongRoot.toAtomicBytes(childTxid);

  const badSigGc = Transaction.fromBytes(grandchild.toBytes());
  signP2pkhInput(badSigGc, 0, wrongKey, p2pkhLock, 50_000, SIGHASH_ALL_FORKID);
  const badSigId = badSigGc.txidHex();
  const badSigBeef = Beef.fromBytes(nonAtomic);
  badSigBeef.mergeRawTx(badSigGc.toBytes());
  const badSigBytes = badSigBeef.toAtomicBytes(badSigId);

  const noForkIdGc = Transaction.fromBytes(grandchild.toBytes());
  const sigLen = noForkIdGc.inputs[0].unlockingScript[0];
  noForkIdGc.inputs[0].unlockingScript[sigLen] = SIGHASH_ALL;
  const noForkIdId = noForkIdGc.txidHex();
  const noForkIdBeef = Beef.fromBytes(nonAtomic);
  noForkIdBeef.mergeRawTx(noForkIdGc.toBytes());
  const noForkIdBytes = noForkIdBeef.toAtomicBytes(noForkIdId);

  const inflated = new Transaction({
    version: 1,
    inputs: [{ prevTxid: childTxid, prevVout: 0, unlockingScript: Buffer.alloc(0), sequence: 0xffffffff }],
    outputs: [{ satoshis: 60_000, lockingScript: p2pkhLock }],
    lockTime: 0,
  });
  signP2pkhInput(inflated, 0, key, p2pkhLock, 50_000, SIGHASH_ALL_FORKID);
  const inflatedId = inflated.txidHex();
  const inflatedBeef = Beef.fromBytes(nonAtomic);
  inflatedBeef.mergeRawTx(inflated.toBytes());
  const inflatedBytes = inflatedBeef.toAtomicBytes(inflatedId);

  const nonFinal = new Transaction({
    version: 1,
    inputs: [{ prevTxid: childTxid, prevVout: 0, unlockingScript: Buffer.alloc(0), sequence: 0xfffffffe }],
    outputs: [{ satoshis: 49_500, lockingScript: p2pkhLock }],
    lockTime: 1_900_000_000,
  });
  signP2pkhInput(nonFinal, 0, key, p2pkhLock, 50_000, SIGHASH_ALL_FORKID);
  const nonFinalId = nonFinal.txidHex();
  const nonFinalBeef = Beef.fromBytes(nonAtomic);
  nonFinalBeef.mergeRawTx(nonFinal.toBytes());
  const nonFinalBytes = nonFinalBeef.toAtomicBytes(nonFinalId);

  const trailing = Buffer.concat([validAtomic, Buffer.from([0x00])]);

  return [
    {
      id: 'pass-valid-unconfirmed-atomic-beef',
      description: 'Valid 2-hop unconfirmed AtomicBEEF anchored to genesis BUMP with valid BIP-143 SIGHASH_FORKID P2PKH sig',
      expectedValid: true,
      expectedErrorCode: null,
      subjectTxid: gcTxid,
      network: 'mainnet',
      headers: [genesis],
      beefBase64: validAtomic.toString('base64'),
      expectedMinedHeight: null,
      fundingKeyHex: key.toString('hex'),
      fundingSatoshis: 49_500,
      fundingVout: 0,
    },
    {
      id: 'pass-valid-mined-coinbase',
      description: 'Valid mined AtomicBEEF verified directly by genesis BUMP at height 0',
      expectedValid: true,
      expectedErrorCode: null,
      subjectTxid: coinbaseTxid,
      network: 'mainnet',
      headers: [genesis],
      beefBase64: validMined.toString('base64'),
      expectedMinedHeight: 0,
    },
    {
      id: 'fail-non-atomic-missing-subject',
      description: 'Non-atomic BEEF without an explicit subjectTxid must fail closed',
      expectedValid: false,
      expectedErrorCode: ErrorCode.SUBJECT_MISMATCH,
      subjectTxid: null,
      network: 'mainnet',
      headers: [genesis],
      beefBase64: nonAtomic.toString('base64'),
      expectedMinedHeight: null,
    },
    {
      id: 'fail-subject-mismatch',
      description: 'AtomicBEEF whose atomic subject disagrees with expected subjectTxid',
      expectedValid: false,
      expectedErrorCode: ErrorCode.SUBJECT_MISMATCH,
      subjectTxid: childTxid,
      network: 'mainnet',
      headers: [genesis],
      beefBase64: validAtomic.toString('base64'),
      expectedMinedHeight: null,
    },
    {
      id: 'fail-missing-parent',
      description: 'AtomicBEEF missing an unproven parent transaction body',
      expectedValid: false,
      expectedErrorCode: ErrorCode.INCOMPLETE_ANCESTRY,
      subjectTxid: gcTxid,
      network: 'mainnet',
      headers: [genesis],
      beefBase64: missingParentBytes.toString('base64'),
      expectedMinedHeight: null,
    },
    {
      id: 'fail-txid-only-stub',
      description: 'AtomicBEEF containing a txid-only stub parent instead of a full tx body',
      expectedValid: false,
      expectedErrorCode: ErrorCode.INCOMPLETE_ANCESTRY,
      subjectTxid: gcTxid,
      network: 'mainnet',
      headers: [genesis],
      beefBase64: stubParentBytes.toString('base64'),
      expectedMinedHeight: null,
    },
    {
      id: 'fail-missing-verified-header',
      description: 'BUMP references block height 123456 with no verified header in chain',
      expectedValid: false,
      expectedErrorCode: ErrorCode.MISSING_VERIFIED_HEADER,
      subjectTxid: gcTxid,
      network: 'mainnet',
      headers: [genesis],
      beefBase64: missingHdrBytes.toString('base64'),
      expectedMinedHeight: null,
    },
    {
      id: 'fail-invalid-bump-merkle-proof',
      description: 'BUMP merkle root does not match verified block header at height 0',
      expectedValid: false,
      expectedErrorCode: ErrorCode.INVALID_BUMP_MERKLE_PROOF,
      subjectTxid: childTxid,
      network: 'mainnet',
      headers: [genesis],
      beefBase64: wrongRootBytes.toString('base64'),
      expectedMinedHeight: null,
    },
    {
      id: 'fail-invalid-signature',
      description: 'P2PKH input signed with the wrong private key',
      expectedValid: false,
      expectedErrorCode: ErrorCode.INVALID_SIGNATURE,
      subjectTxid: badSigId,
      network: 'mainnet',
      headers: [genesis],
      beefBase64: badSigBytes.toString('base64'),
      expectedMinedHeight: null,
    },
    {
      id: 'fail-missing-sighash-forkid',
      description: 'P2PKH signature stripped of mandatory BSV SIGHASH_FORKID flag',
      expectedValid: false,
      expectedErrorCode: ErrorCode.INVALID_SIGNATURE,
      subjectTxid: noForkIdId,
      network: 'mainnet',
      headers: [genesis],
      beefBase64: noForkIdBytes.toString('base64'),
      expectedMinedHeight: null,
    },
    {
      id: 'fail-value-inflation',
      description: 'Unproven transaction outputs (60,000) exceed input value (50,000)',
      expectedValid: false,
      expectedErrorCode: ErrorCode.INVALID_VALUE_CONSERVATION,
      subjectTxid: inflatedId,
      network: 'mainnet',
      headers: [genesis],
      beefBase64: inflatedBytes.toString('base64'),
      expectedMinedHeight: null,
    },
    {
      id: 'fail-tx-not-final',
      description: 'Unconfirmed transaction has non-final BRC-67 lockTime and sequence',
      expectedValid: false,
      expectedErrorCode: ErrorCode.TX_NOT_FINAL,
      subjectTxid: nonFinalId,
      network: 'mainnet',
      headers: [genesis],
      beefBase64: nonFinalBytes.toString('base64'),
      expectedMinedHeight: null,
    },
    {
      id: 'fail-trailing-bytes',
      description: 'AtomicBEEF payload contains unexpected trailing byte',
      expectedValid: false,
      expectedErrorCode: ErrorCode.BEEF_PARSE_ERROR,
      subjectTxid: gcTxid,
      network: 'mainnet',
      headers: [genesis],
      beefBase64: trailing.toString('base64'),
      expectedMinedHeight: null,
    },
  ];
}
