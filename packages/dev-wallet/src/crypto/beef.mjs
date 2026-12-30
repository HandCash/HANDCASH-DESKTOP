// Copyright HandCash. Licensed under the Apache License, Version 2.0.
// Pure-Node 22 Bitcoin transaction, BIP-143 SIGHASH_FORKID P2PKH signer/verifier,
// BRC-74 BUMP, 80-byte PoW BlockHeader/HeaderChain, and BRC-62/95/96 BEEF/AtomicBEEF
// + unified `verifyBeefSpv` mirroring `handcash-bitcoin` 1:1.

import { DevWalletError, ErrorCode } from '../errors.mjs';
import {
  bytesToBigInt,
  bytesToHex,
  doubleSha256,
  hash160,
  hexToBytes,
  publicKeyFromPrivate,
  reverseBytes,
  signEcdsaDer,
  verifyEcdsaDer,
} from './secp256k1.mjs';

export const SIGHASH_ALL = 0x01;
export const SIGHASH_NONE = 0x02;
export const SIGHASH_SINGLE = 0x03;
export const SIGHASH_FORKID = 0x40;
export const SIGHASH_ANYONECANPAY = 0x80;
export const SIGHASH_ALL_FORKID = SIGHASH_ALL | SIGHASH_FORKID;
export const DEFAULT_BSV_DUST_THRESHOLD_SATS = 546;
export const DEFAULT_SAT_PER_KB = 100;

export const BEEF_V1_MAGIC = Buffer.from([0x01, 0x00, 0xbe, 0xef]);
export const BEEF_V2_MAGIC = Buffer.from([0x02, 0x00, 0xbe, 0xef]);
export const ATOMIC_BEEF_PREFIX = Buffer.from([0x01, 0x01, 0x01, 0x01]);
export const BSV_POW_LIMIT_BE = Buffer.from(
  '00000000ffffffffffffffffffffffffffffffffffffffffffffffffffffffff',
  'hex',
);
export const BSV_GENESIS_TIME_MAINNET = 1231006505;
export const BSV_MAX_FUTURE_SECS = 2 * 60 * 60;

// ─── Binary Reader / Writer ───────────────────────────────────────────────────

export class BinaryReader {
  constructor(buf) {
    this.buf = Buffer.from(buf);
    this.pos = 0;
  }
  remaining() {
    return this.buf.length - this.pos;
  }
  readU8() {
    if (this.pos >= this.buf.length) {
      throw new DevWalletError(ErrorCode.BEEF_PARSE_ERROR, 'unexpected EOF reading u8');
    }
    return this.buf[this.pos++];
  }
  readSlice(n) {
    if (n < 0 || this.pos + n > this.buf.length) {
      throw new DevWalletError(ErrorCode.BEEF_PARSE_ERROR, `unexpected EOF reading ${n} bytes`);
    }
    const out = this.buf.subarray(this.pos, this.pos + n);
    this.pos += n;
    return Buffer.from(out);
  }
  readU32LE() {
    const s = this.readSlice(4);
    return s.readUInt32LE(0);
  }
  readU64LE() {
    const s = this.readSlice(8);
    const v = s.readBigUInt64LE(0);
    if (v > BigInt(Number.MAX_SAFE_INTEGER)) {
      throw new DevWalletError(ErrorCode.INVALID_VALUE_CONSERVATION, 'u64 exceeds safe integer');
    }
    return Number(v);
  }
  readVarInt() {
    const first = this.readU8();
    if (first < 0xfd) return first;
    if (first === 0xfd) return this.readSlice(2).readUInt16LE(0);
    if (first === 0xfe) return this.readU32LE();
    return this.readU64LE();
  }
  readVarBytes() {
    const len = this.readVarInt();
    return this.readSlice(len);
  }
}

export function writeVarInt(n) {
  if (n < 0xfd) return Buffer.from([n]);
  if (n <= 0xffff) {
    const b = Buffer.alloc(3);
    b[0] = 0xfd;
    b.writeUInt16LE(n, 1);
    return b;
  }
  if (n <= 0xffffffff) {
    const b = Buffer.alloc(5);
    b[0] = 0xfe;
    b.writeUInt32LE(n, 1);
    return b;
  }
  const b = Buffer.alloc(9);
  b[0] = 0xff;
  b.writeBigUInt64LE(BigInt(n), 1);
  return b;
}

export function writeU32LE(n) {
  const b = Buffer.alloc(4);
  b.writeUInt32LE(n >>> 0, 0);
  return b;
}

export function writeU64LE(n) {
  const b = Buffer.alloc(8);
  b.writeBigUInt64LE(BigInt(n), 0);
  return b;
}

export function pushScriptData(data) {
  const buf = Buffer.from(data);
  const len = buf.length;
  if (len <= 75) return Buffer.concat([Buffer.from([len]), buf]);
  if (len <= 0xff) return Buffer.concat([Buffer.from([0x4c, len]), buf]);
  if (len <= 0xffff) {
    const h = Buffer.alloc(3);
    h[0] = 0x4d;
    h.writeUInt16LE(len, 1);
    return Buffer.concat([h, buf]);
  }
  const h = Buffer.alloc(5);
  h[0] = 0x4e;
  h.writeUInt32LE(len, 1);
  return Buffer.concat([h, buf]);
}

// ─── Transaction & BIP-143 Signer / Verifier ──────────────────────────────────

export class Transaction {
  constructor({ version = 1, inputs = [], outputs = [], lockTime = 0 } = {}) {
    this.version = version;
    this.inputs = inputs.map((i) => ({
      prevTxid: String(i.prevTxid).trim().toLowerCase(),
      prevVout: Number(i.prevVout),
      unlockingScript: Buffer.from(i.unlockingScript || []),
      sequence: i.sequence === undefined ? 0xffffffff : Number(i.sequence),
    }));
    this.outputs = outputs.map((o) => ({
      satoshis: Number(o.satoshis),
      lockingScript: Buffer.from(o.lockingScript || []),
    }));
    this.lockTime = Number(lockTime);
  }

  static readFrom(r) {
    const version = r.readU32LE();
    const nIn = r.readVarInt();
    const inputs = [];
    for (let i = 0; i < nIn; i++) {
      const prevRaw = r.readSlice(32);
      const prevVout = r.readU32LE();
      const unlockingScript = r.readVarBytes();
      const sequence = r.readU32LE();
      inputs.push({
        prevTxid: bytesToHex(reverseBytes(prevRaw)),
        prevVout,
        unlockingScript,
        sequence,
      });
    }
    const nOut = r.readVarInt();
    const outputs = [];
    for (let i = 0; i < nOut; i++) {
      const satoshis = r.readU64LE();
      const lockingScript = r.readVarBytes();
      outputs.push({ satoshis, lockingScript });
    }
    const lockTime = r.readU32LE();
    return new Transaction({ version, inputs, outputs, lockTime });
  }

  static fromBytes(bytes) {
    const r = new BinaryReader(bytes);
    const tx = Transaction.readFrom(r);
    if (r.remaining() !== 0) {
      throw new DevWalletError(ErrorCode.BEEF_PARSE_ERROR, `${r.remaining()} trailing bytes in tx`);
    }
    return tx;
  }

  toBytes() {
    const parts = [writeU32LE(this.version), writeVarInt(this.inputs.length)];
    for (const inp of this.inputs) {
      const prev = hexToBytes(inp.prevTxid, 'prevTxid');
      if (prev.length !== 32) {
        throw new DevWalletError(ErrorCode.BEEF_PARSE_ERROR, 'prevTxid must be 32 bytes');
      }
      parts.push(reverseBytes(prev), writeU32LE(inp.prevVout), writeVarInt(inp.unlockingScript.length), inp.unlockingScript, writeU32LE(inp.sequence));
    }
    parts.push(writeVarInt(this.outputs.length));
    for (const out of this.outputs) {
      parts.push(writeU64LE(out.satoshis), writeVarInt(out.lockingScript.length), out.lockingScript);
    }
    parts.push(writeU32LE(this.lockTime));
    return Buffer.concat(parts);
  }

  txidInternalBytes() {
    return doubleSha256(this.toBytes());
  }

  txidHex() {
    return bytesToHex(reverseBytes(this.txidInternalBytes()));
  }

  isFinal() {
    return this.lockTime === 0 || this.inputs.every((i) => i.sequence === 0xffffffff);
  }
}

export function isStandardP2pkhScript(script) {
  const b = Buffer.from(script);
  return b.length === 25 && b[0] === 0x76 && b[1] === 0xa9 && b[2] === 0x14 && b[23] === 0x88 && b[24] === 0xac;
}

export function validateBsvSighashType(sighashType) {
  if ((sighashType & SIGHASH_FORKID) === 0) {
    throw new DevWalletError(
      ErrorCode.INVALID_SIGNATURE,
      `sighash type 0x${sighashType.toString(16)} is missing mandatory SIGHASH_FORKID`,
    );
  }
  const baseScope = sighashType & 0x1f;
  if (baseScope !== SIGHASH_ALL && baseScope !== SIGHASH_NONE && baseScope !== SIGHASH_SINGLE) {
    throw new DevWalletError(
      ErrorCode.INVALID_SIGNATURE,
      `sighash type 0x${sighashType.toString(16)} has invalid base scope`,
    );
  }
  const allowed = 0x03 | SIGHASH_FORKID | SIGHASH_ANYONECANPAY;
  if ((sighashType & ~allowed) !== 0) {
    throw new DevWalletError(
      ErrorCode.INVALID_SIGNATURE,
      `sighash type 0x${sighashType.toString(16)} has undefined flag bits`,
    );
  }
}

export function bip143Sighash(tx, inputIndex, prevLockingScript, prevSatoshis, sighashType) {
  validateBsvSighashType(sighashType);
  const input = tx.inputs[inputIndex];
  if (!input) throw new DevWalletError(ErrorCode.INVALID_SIGNATURE, 'inputIndex out of range');
  const baseScope = sighashType & 0x1f;
  const anyoneCanPay = (sighashType & SIGHASH_ANYONECANPAY) !== 0;

  const hashPrevouts = anyoneCanPay
    ? Buffer.alloc(32)
    : doubleSha256(Buffer.concat(tx.inputs.map((i) => Buffer.concat([reverseBytes(hexToBytes(i.prevTxid)), writeU32LE(i.prevVout)]))));

  const hashSequence = anyoneCanPay || baseScope === SIGHASH_SINGLE || baseScope === SIGHASH_NONE
    ? Buffer.alloc(32)
    : doubleSha256(Buffer.concat(tx.inputs.map((i) => writeU32LE(i.sequence))));

  let hashOutputs;
  if (baseScope !== SIGHASH_SINGLE && baseScope !== SIGHASH_NONE) {
    hashOutputs = doubleSha256(Buffer.concat(tx.outputs.map((o) => Buffer.concat([writeU64LE(o.satoshis), writeVarInt(o.lockingScript.length), o.lockingScript]))));
  } else if (baseScope === SIGHASH_SINGLE && inputIndex < tx.outputs.length) {
    const o = tx.outputs[inputIndex];
    hashOutputs = doubleSha256(Buffer.concat([writeU64LE(o.satoshis), writeVarInt(o.lockingScript.length), o.lockingScript]));
  } else {
    hashOutputs = Buffer.alloc(32);
  }

  const scriptBuf = Buffer.from(prevLockingScript);
  const preimage = Buffer.concat([
    writeU32LE(tx.version),
    hashPrevouts,
    hashSequence,
    reverseBytes(hexToBytes(input.prevTxid)),
    writeU32LE(input.prevVout),
    writeVarInt(scriptBuf.length),
    scriptBuf,
    writeU64LE(prevSatoshis),
    writeU32LE(input.sequence),
    hashOutputs,
    writeU32LE(tx.lockTime),
    writeU32LE(sighashType),
  ]);
  return doubleSha256(preimage);
}

export function signP2pkhInput(tx, inputIndex, privBytes, prevLockingScript, prevSatoshis, sighashType = SIGHASH_ALL_FORKID) {
  const digest = bip143Sighash(tx, inputIndex, prevLockingScript, prevSatoshis, sighashType);
  const der = signEcdsaDer(privBytes, digest);
  const sigWithHashType = Buffer.concat([der, Buffer.from([sighashType & 0xff])]);
  const pub = publicKeyFromPrivate(privBytes);
  tx.inputs[inputIndex].unlockingScript = Buffer.concat([pushScriptData(sigWithHashType), pushScriptData(pub)]);
}

export function verifyP2pkhInput(tx, inputIndex, prevLockingScript, prevSatoshis) {
  const unlocking = tx.inputs[inputIndex]?.unlockingScript;
  if (!unlocking || unlocking.length < 40) return false;
  const sigLen = unlocking[0];
  if (sigLen < 9 || sigLen > 73 || unlocking.length < 1 + sigLen + 1) return false;
  const sigWithType = unlocking.subarray(1, 1 + sigLen);
  const pubLen = unlocking[1 + sigLen];
  if ((pubLen !== 33 && pubLen !== 65) || unlocking.length !== 1 + sigLen + 1 + pubLen) return false;
  const pubkey = unlocking.subarray(2 + sigLen, 2 + sigLen + pubLen);
  const expectedPkh = Buffer.from(prevLockingScript).subarray(3, 23);
  if (!hash160(pubkey).equals(expectedPkh)) return false;
  const sighashType = sigWithType[sigWithType.length - 1];
  validateBsvSighashType(sighashType);
  const derSig = sigWithType.subarray(0, sigWithType.length - 1);
  const digest = bip143Sighash(tx, inputIndex, prevLockingScript, prevSatoshis, sighashType);
  return verifyEcdsaDer(pubkey, digest, derSig);
}

export function estimateP2pkhFee(numInputs, outputs, satPerKb = DEFAULT_SAT_PER_KB) {
  const varintLen = (n) => (n < 0xfd ? 1 : n <= 0xffff ? 3 : n <= 0xffffffff ? 5 : 9);
  let bytes = 4 + varintLen(numInputs) + numInputs * (36 + 1 + 107 + 4) + varintLen(outputs.length) + 4;
  for (const o of outputs) {
    bytes += 8 + varintLen(o.lockingScript.length) + o.lockingScript.length;
  }
  return Math.max(1, Math.ceil((bytes * satPerKb) / 1000));
}

export function buildAndSignP2pkhTx(inputs, outputs, changeScript, satPerKb = DEFAULT_SAT_PER_KB) {
  if (!inputs.length) {
    throw new DevWalletError(ErrorCode.INSUFFICIENT_FUNDS, 'transaction requires at least one input');
  }
  const totalIn = inputs.reduce((s, i) => s + i.satoshis, 0);
  const totalOut = outputs.reduce((s, o) => s + o.satoshis, 0);
  const feeNoChange = estimateP2pkhFee(inputs.length, outputs, satPerKb);
  if (totalIn < totalOut + feeNoChange) {
    throw new DevWalletError(ErrorCode.INSUFFICIENT_FUNDS, `insufficient funds: have ${totalIn}, need ${totalOut + feeNoChange}`);
  }
  const finalOutputs = outputs.map((o) => ({ satoshis: o.satoshis, lockingScript: Buffer.from(o.lockingScript) }));
  let changeSats = null;
  let fee;
  if (changeScript) {
    const withChange = [...finalOutputs, { satoshis: 0, lockingScript: Buffer.from(changeScript) }];
    const feeWithChange = estimateP2pkhFee(inputs.length, withChange, satPerKb);
    const rem = totalIn - totalOut - feeWithChange;
    if (rem >= DEFAULT_BSV_DUST_THRESHOLD_SATS) {
      finalOutputs.push({ satoshis: rem, lockingScript: Buffer.from(changeScript) });
      changeSats = rem;
      fee = feeWithChange;
    } else {
      fee = totalIn - totalOut;
    }
  } else {
    fee = totalIn - totalOut;
  }
  const tx = new Transaction({
    version: 1,
    inputs: inputs.map((i) => ({
      prevTxid: i.prevTxid,
      prevVout: i.prevVout,
      unlockingScript: Buffer.alloc(0),
      sequence: 0xffffffff,
    })),
    outputs: finalOutputs,
    lockTime: 0,
  });
  for (let i = 0; i < inputs.length; i++) {
    signP2pkhInput(tx, i, inputs[i].privkey, inputs[i].lockingScript, inputs[i].satoshis, SIGHASH_ALL_FORKID);
  }
  return { tx, feeSats: fee, changeSats };
}

// ─── Block Headers & PoW Checkpoints ──────────────────────────────────────────

export const MAINNET_GENESIS = Object.freeze({
  height: 0,
  hash: '000000000019d6689c085ae165831e934ff763ae46a2a6c172b3f1b60a8ce26f',
  version: 1,
  previousHash: '00'.repeat(32),
  merkleRoot: '4a5e1e4baab89f3a32518a88c31bc87f618f76673e2cc77ab2127b7afdeda33b',
  time: 1231006505,
  bits: 0x1d00ffff,
  nonce: 2083236893,
});

export const MAINNET_CHECKPOINT = Object.freeze({
  height: 961050,
  hash: '00000000000000000e2e62982f87d12ca324601202d2756e647ed563814bc1d5',
  version: 570425344,
  previousHash: '0000000000000000294da54b46a24f633c993c08c4d39f2ee77e8a79f9372928',
  merkleRoot: '9eeba4783ae30192259095ce3f7d80838ef776687e40057aaa2f184fd8b116cb',
  time: 1785984619,
  bits: 0x182a891d,
  nonce: 2362473015,
});

export const TESTNET_GENESIS = Object.freeze({
  height: 0,
  hash: '000000000933ea01ad0ee984209779baaec3ced90fa3f408719526f8d77f4943',
  version: 1,
  previousHash: '00'.repeat(32),
  merkleRoot: '4a5e1e4baab89f3a32518a88c31bc87f618f76673e2cc77ab2127b7afdeda33b',
  time: 1296688602,
  bits: 0x1d00ffff,
  nonce: 414098458,
});

export function checkpointsForNetwork(network = 'mainnet') {
  const n = String(network || 'mainnet').toLowerCase();
  if (n === 'test' || n === 'testnet') return [TESTNET_GENESIS];
  if (n === 'main' || n === 'mainnet') return [MAINNET_GENESIS, MAINNET_CHECKPOINT];
  throw new DevWalletError(ErrorCode.INVALID_PARAM, `unsupported network: ${network}`);
}

export function targetFromBits(bits) {
  const exponent = (bits >>> 24) & 0xff;
  const mantissa = bits & 0x007fffff;
  if ((bits & 0x00800000) !== 0 || mantissa === 0 || exponent === 0 || exponent > 32) {
    return null;
  }
  const target = Buffer.alloc(32);
  const mBytes = [(mantissa >>> 16) & 0xff, (mantissa >>> 8) & 0xff, mantissa & 0xff];
  if (exponent <= 3) {
    const shift = 3 - exponent;
    for (let i = 0; i < exponent; i++) {
      target[32 - exponent + i] = mBytes[i + shift];
    }
  } else {
    const start = 32 - exponent;
    target[start] = mBytes[0];
    target[start + 1] = mBytes[1];
    target[start + 2] = mBytes[2];
  }
  return target;
}

export function serializeHeader80(h) {
  const prev = hexToBytes(h.previousHash, 'previousHash');
  const root = hexToBytes(h.merkleRoot, 'merkleRoot');
  if (prev.length !== 32 || root.length !== 32) {
    throw new DevWalletError(ErrorCode.INVALID_HEADER_POW, 'previousHash and merkleRoot must be 32 bytes');
  }
  return Buffer.concat([
    writeU32LE(h.version),
    reverseBytes(prev),
    reverseBytes(root),
    writeU32LE(h.time),
    writeU32LE(h.bits),
    writeU32LE(h.nonce),
  ]);
}

export function verifyHeaderPow(h, powLimitBe = BSV_POW_LIMIT_BE, nowSecs = null) {
  const raw80 = serializeHeader80(h);
  const hashBe = reverseBytes(doubleSha256(raw80));
  if (bytesToHex(hashBe) !== String(h.hash || '').trim().toLowerCase()) {
    throw new DevWalletError(ErrorCode.INVALID_HEADER_POW, 'header hash mismatch');
  }
  const target = targetFromBits(h.bits);
  if (!target) {
    throw new DevWalletError(ErrorCode.INVALID_HEADER_POW, `invalid compact bits 0x${h.bits.toString(16)}`);
  }
  if (bytesToBigInt(target) > bytesToBigInt(powLimitBe)) {
    throw new DevWalletError(ErrorCode.INVALID_HEADER_POW, 'header target exceeds PoW limit');
  }
  if (bytesToBigInt(hashBe) > bytesToBigInt(target)) {
    throw new DevWalletError(ErrorCode.INVALID_HEADER_POW, 'header hash does not meet PoW target');
  }
  if (h.time < BSV_GENESIS_TIME_MAINNET) {
    throw new DevWalletError(ErrorCode.INVALID_HEADER_POW, 'header timestamp predates genesis');
  }
  if (nowSecs !== null && h.time > nowSecs + BSV_MAX_FUTURE_SECS) {
    throw new DevWalletError(ErrorCode.INVALID_HEADER_POW, 'header timestamp too far in future');
  }
}

// ─── BRC-74 BUMP ──────────────────────────────────────────────────────────────

export class Bump {
  constructor({ blockHeight, path }) {
    this.blockHeight = Number(blockHeight);
    this.path = path;
  }

  static readFrom(r) {
    const blockHeight = r.readVarInt();
    const treeHeight = r.readU8();
    const path = [];
    for (let lvl = 0; lvl < treeHeight; lvl++) {
      const count = r.readVarInt();
      const leaves = [];
      for (let i = 0; i < count; i++) {
        const offset = r.readVarInt();
        const flags = r.readU8();
        const duplicate = (flags & 1) !== 0;
        const txid = (flags & 2) !== 0;
        const hash = duplicate ? null : r.readSlice(32);
        leaves.push({ offset, hash, txid, duplicate });
      }
      path.push(leaves);
    }
    return new Bump({ blockHeight, path });
  }

  toBytes() {
    const parts = [writeVarInt(this.blockHeight), Buffer.from([this.path.length])];
    for (const level of this.path) {
      parts.push(writeVarInt(level.length));
      for (const leaf of level) {
        parts.push(writeVarInt(leaf.offset));
        const flags = (leaf.duplicate ? 1 : 0) | (leaf.txid ? 2 : 0);
        parts.push(Buffer.from([flags]));
        if (!leaf.duplicate) {
          parts.push(Buffer.from(leaf.hash));
        }
      }
    }
    return Buffer.concat(parts);
  }

  computeMerkleRoot(txidHex) {
    const target = reverseBytes(hexToBytes(txidHex, 'txid'));
    if (!this.path.length) {
      throw new DevWalletError(ErrorCode.INVALID_BUMP_MERKLE_PROOF, 'empty BUMP path');
    }
    const leaf = this.path[0].find((l) => l.hash && Buffer.from(l.hash).equals(target));
    if (!leaf) {
      throw new DevWalletError(ErrorCode.INVALID_BUMP_MERKLE_PROOF, `txid ${txidHex} not present in BUMP`);
    }
    let curHash = Buffer.from(target);
    let curOffset = leaf.offset;
    for (let lvl = 0; lvl < this.path.length; lvl++) {
      const siblingOffset = curOffset ^ 1;
      const sib = this.path[lvl].find((l) => l.offset === siblingOffset);
      if (!sib) {
        if (lvl === 0 && this.path.length === 1 && curOffset === 0) {
          return bytesToHex(reverseBytes(curHash));
        }
        throw new DevWalletError(ErrorCode.INVALID_BUMP_MERKLE_PROOF, `missing BUMP sibling at level ${lvl}`);
      }
      const sibHash = sib.duplicate ? curHash : Buffer.from(sib.hash);
      const combined = curOffset % 2 === 0 ? Buffer.concat([curHash, sibHash]) : Buffer.concat([sibHash, curHash]);
      curHash = doubleSha256(combined);
      curOffset = Math.floor(curOffset / 2);
    }
    return bytesToHex(reverseBytes(curHash));
  }

  verifyAgainstHeader(txidHex, header) {
    if (header.height !== this.blockHeight) {
      throw new DevWalletError(ErrorCode.INVALID_BUMP_MERKLE_PROOF, 'BUMP blockHeight disagrees with header');
    }
    const root = this.computeMerkleRoot(txidHex);
    if (root !== String(header.merkleRoot || '').trim().toLowerCase()) {
      throw new DevWalletError(
        ErrorCode.INVALID_BUMP_MERKLE_PROOF,
        `BUMP merkle root ${root} does not match header merkleRoot ${header.merkleRoot}`,
      );
    }
    return root;
  }
}

// ─── BEEF & AtomicBEEF ────────────────────────────────────────────────────────

export class Beef {
  constructor({ atomicTxid = null, bumps = [], txs = new Map() } = {}) {
    this.atomicTxid = atomicTxid;
    this.bumps = bumps;
    this.txs = txs;
  }

  static fromBytes(bytes) {
    const r = new BinaryReader(bytes);
    let atomicTxid = null;
    let magic = r.readSlice(4);
    if (magic.equals(ATOMIC_BEEF_PREFIX)) {
      atomicTxid = bytesToHex(reverseBytes(r.readSlice(32)));
      magic = r.readSlice(4);
    }
    let isV2;
    if (magic.equals(BEEF_V2_MAGIC)) isV2 = true;
    else if (magic.equals(BEEF_V1_MAGIC)) isV2 = false;
    else throw new DevWalletError(ErrorCode.BEEF_PARSE_ERROR, `unsupported BEEF magic ${bytesToHex(magic)}`);

    const nBumps = r.readVarInt();
    const bumps = [];
    for (let i = 0; i < nBumps; i++) bumps.push(Bump.readFrom(r));

    const nTxs = r.readVarInt();
    const txs = new Map();
    for (let i = 0; i < nTxs; i++) {
      if (isV2) {
        const format = r.readU8();
        if (format === 0) {
          const tx = Transaction.readFrom(r);
          const txid = tx.txidHex();
          txs.set(txid, { txid, tx, bumpIndex: null, isTxidOnly: false });
        } else if (format === 1) {
          const bumpIndex = r.readVarInt();
          if (bumpIndex >= bumps.length) {
            throw new DevWalletError(ErrorCode.INVALID_BUMP_MERKLE_PROOF, 'bumpIndex out of range');
          }
          const tx = Transaction.readFrom(r);
          const txid = tx.txidHex();
          txs.set(txid, { txid, tx, bumpIndex, isTxidOnly: false });
        } else if (format === 2) {
          const txid = bytesToHex(reverseBytes(r.readSlice(32)));
          txs.set(txid, { txid, tx: null, bumpIndex: null, isTxidOnly: true });
        } else {
          throw new DevWalletError(ErrorCode.BEEF_PARSE_ERROR, `unknown BEEF v2 format ${format}`);
        }
      } else {
        const tx = Transaction.readFrom(r);
        const txid = tx.txidHex();
        const hasBump = r.readU8();
        const bumpIndex = hasBump ? r.readVarInt() : null;
        if (bumpIndex !== null && bumpIndex >= bumps.length) {
          throw new DevWalletError(ErrorCode.INVALID_BUMP_MERKLE_PROOF, 'bumpIndex out of range');
        }
        txs.set(txid, { txid, tx, bumpIndex, isTxidOnly: false });
      }
    }
    if (r.remaining() !== 0) {
      throw new DevWalletError(ErrorCode.BEEF_PARSE_ERROR, `${r.remaining()} unexpected trailing byte(s)`);
    }
    return new Beef({ atomicTxid, bumps, txs });
  }

  mergeRawTx(rawBytes) {
    const tx = Transaction.fromBytes(rawBytes);
    const txid = tx.txidHex();
    const prev = this.txs.get(txid);
    this.txs.set(txid, { txid, tx, bumpIndex: prev?.bumpIndex ?? null, isTxidOnly: false });
    return txid;
  }

  mergeBeef(other) {
    const bumpOffset = this.bumps.length;
    for (const b of other.bumps) this.bumps.push(b);
    for (const [txid, entry] of other.txs.entries()) {
      const existing = this.txs.get(txid);
      const mappedBump = entry.bumpIndex !== null ? entry.bumpIndex + bumpOffset : null;
      if (!existing || (existing.isTxidOnly && !entry.isTxidOnly)) {
        this.txs.set(txid, {
          txid,
          tx: entry.tx,
          bumpIndex: mappedBump ?? existing?.bumpIndex ?? null,
          isTxidOnly: entry.isTxidOnly,
        });
      } else if (existing.bumpIndex === null && mappedBump !== null) {
        existing.bumpIndex = mappedBump;
      }
    }
  }

  linkMatchingBumps() {
    for (const [txid, entry] of this.txs.entries()) {
      if (entry.bumpIndex !== null) continue;
      const internal = reverseBytes(hexToBytes(txid));
      for (let i = 0; i < this.bumps.length; i++) {
        const b = this.bumps[i];
        if (b.path[0]?.some((l) => l.hash && Buffer.from(l.hash).equals(internal))) {
          entry.bumpIndex = i;
          break;
        }
      }
    }
  }

  findTx(txid) {
    return this.txs.get(String(txid).toLowerCase())?.tx ?? null;
  }

  topologicalOrder() {
    const visited = new Set();
    const order = [];
    const visit = (txid) => {
      if (visited.has(txid)) return;
      visited.add(txid);
      const entry = this.txs.get(txid);
      if (entry?.tx) {
        for (const inp of entry.tx.inputs) {
          if (this.txs.has(inp.prevTxid)) visit(inp.prevTxid);
        }
      }
      order.push(txid);
    };
    for (const txid of this.txs.keys()) visit(txid);
    return order;
  }

  pruneForRoots(rootTxids) {
    const neededTxs = new Set();
    const neededBumps = new Set();
    const stack = rootTxids.map((t) => t.toLowerCase());
    while (stack.length) {
      const id = stack.pop();
      if (neededTxs.has(id)) continue;
      const entry = this.txs.get(id);
      if (!entry) continue;
      neededTxs.add(id);
      if (entry.bumpIndex !== null) {
        neededBumps.add(entry.bumpIndex);
        continue; // BUMP terminates ancestry branch
      }
      if (entry.tx) {
        for (const inp of entry.tx.inputs) {
          stack.push(inp.prevTxid);
        }
      }
    }
    const bumpMap = new Map();
    const bumps = [];
    for (const oldIdx of [...neededBumps].sort((a, b) => a - b)) {
      bumpMap.set(oldIdx, bumps.length);
      bumps.push(this.bumps[oldIdx]);
    }
    const txs = new Map();
    for (const id of neededTxs) {
      const e = this.txs.get(id);
      txs.set(id, {
        txid: id,
        tx: e.tx,
        bumpIndex: e.bumpIndex !== null ? (bumpMap.get(e.bumpIndex) ?? null) : null,
        isTxidOnly: e.isTxidOnly,
      });
    }
    return new Beef({ atomicTxid: null, bumps, txs });
  }

  toBytes() {
    const parts = [BEEF_V2_MAGIC, writeVarInt(this.bumps.length)];
    for (const b of this.bumps) parts.push(b.toBytes());
    const order = this.topologicalOrder();
    parts.push(writeVarInt(order.length));
    for (const txid of order) {
      const entry = this.txs.get(txid);
      if (entry.isTxidOnly || !entry.tx) {
        parts.push(Buffer.from([2]), reverseBytes(hexToBytes(txid)));
      } else if (entry.bumpIndex !== null) {
        parts.push(Buffer.from([1]), writeVarInt(entry.bumpIndex), entry.tx.toBytes());
      } else {
        parts.push(Buffer.from([0]), entry.tx.toBytes());
      }
    }
    return Buffer.concat(parts);
  }

  toAtomicBytes(subjectTxid) {
    const subj = String(subjectTxid).trim().toLowerCase();
    if (!/^[0-9a-f]{64}$/.test(subj)) {
      throw new DevWalletError(ErrorCode.SUBJECT_MISMATCH, `invalid subject txid: ${subjectTxid}`);
    }
    return Buffer.concat([ATOMIC_BEEF_PREFIX, reverseBytes(hexToBytes(subj)), this.toBytes()]);
  }

  efBytesFor(txid) {
    const tx = this.findTx(txid);
    if (!tx) throw new DevWalletError(ErrorCode.INCOMPLETE_ANCESTRY, `missing tx ${txid} for EF`);
    const parts = [
      writeU32LE(tx.version),
      Buffer.from([0x00, 0x00, 0x00, 0x00, 0x00, 0xef]),
      writeVarInt(tx.inputs.length),
    ];
    for (const inp of tx.inputs) {
      const parent = this.findTx(inp.prevTxid);
      const prevOut = parent?.outputs?.[inp.prevVout];
      if (!prevOut) {
        throw new DevWalletError(ErrorCode.INCOMPLETE_ANCESTRY, `missing parent output ${inp.prevTxid}.${inp.prevVout} for EF`);
      }
      parts.push(
        reverseBytes(hexToBytes(inp.prevTxid)),
        writeU32LE(inp.prevVout),
        writeVarInt(inp.unlockingScript.length),
        inp.unlockingScript,
        writeU32LE(inp.sequence),
        writeU64LE(prevOut.satoshis),
        writeVarInt(prevOut.lockingScript.length),
        prevOut.lockingScript,
      );
    }
    parts.push(writeVarInt(tx.outputs.length));
    for (const out of tx.outputs) {
      parts.push(writeU64LE(out.satoshis), writeVarInt(out.lockingScript.length), out.lockingScript);
    }
    parts.push(writeU32LE(tx.lockTime));
    return Buffer.concat(parts);
  }
}

// ─── Unified verifyBeefSpv (1:1 with handcash-bitcoin::verify_beef_spv) ───────

function normalizeTxid(raw) {
  const norm = String(raw || '').trim().toLowerCase();
  if (!/^[0-9a-f]{64}$/.test(norm)) {
    throw new DevWalletError(ErrorCode.SUBJECT_MISMATCH, `invalid txid: ${raw}`);
  }
  return norm;
}

export function verifyBeefSpv(beefOrBytes, options = {}) {
  const beef = beefOrBytes instanceof Beef ? beefOrBytes : Beef.fromBytes(beefOrBytes);
  if (beef.txs.size === 0) {
    throw new DevWalletError(ErrorCode.BEEF_PARSE_ERROR, 'empty BEEF');
  }
  let subject;
  if (beef.atomicTxid && options.subjectTxid) {
    const a = normalizeTxid(beef.atomicTxid);
    const e = normalizeTxid(options.subjectTxid);
    if (a !== e) {
      throw new DevWalletError(ErrorCode.SUBJECT_MISMATCH, `AtomicBEEF subject ${a} does not match expected subject ${e}`);
    }
    subject = a;
  } else if (beef.atomicTxid) {
    subject = normalizeTxid(beef.atomicTxid);
  } else if (options.subjectTxid) {
    subject = normalizeTxid(options.subjectTxid);
  } else {
    throw new DevWalletError(ErrorCode.SUBJECT_MISMATCH, 'non-atomic BEEF requires an explicit subject txid');
  }

  const headerMap = new Map();
  for (const cp of checkpointsForNetwork(options.network || 'mainnet')) {
    headerMap.set(cp.height, cp);
  }
  for (const h of options.headers || []) {
    if (!options.allowUnverifiedTestHeaders) {
      verifyHeaderPow(h, BSV_POW_LIMIT_BE, null);
    }
    headerMap.set(h.height, h);
  }

  const visiting = new Set();
  const verified = new Set();
  const verifiedBumps = new Set();
  let subjectMined = null;

  const dfs = (txid) => {
    if (verified.has(txid)) return;
    if (visiting.has(txid)) {
      throw new DevWalletError(ErrorCode.INCOMPLETE_ANCESTRY, `cycle detected in BEEF ancestry at ${txid}`);
    }
    visiting.add(txid);

    const entry = beef.txs.get(txid);
    if (!entry) {
      throw new DevWalletError(ErrorCode.INCOMPLETE_ANCESTRY, `missing tx ${txid} in BEEF`);
    }
    if (entry.isTxidOnly) {
      throw new DevWalletError(ErrorCode.INCOMPLETE_ANCESTRY, `txid-only stub ${txid} is not allowed in SPV verification`);
    }
    if (!entry.tx) {
      throw new DevWalletError(ErrorCode.INCOMPLETE_ANCESTRY, `missing transaction body for ${txid} in BEEF`);
    }
    const computed = entry.tx.txidHex();
    if (computed !== txid) {
      throw new DevWalletError(ErrorCode.INCOMPLETE_ANCESTRY, `tx body hash ${computed} does not match BEEF key ${txid}`);
    }

    if (entry.bumpIndex !== null) {
      const bump = beef.bumps[entry.bumpIndex];
      if (!bump) {
        throw new DevWalletError(ErrorCode.INVALID_BUMP_MERKLE_PROOF, 'bumpIndex out of range');
      }
      const header = headerMap.get(bump.blockHeight);
      if (!header) {
        throw new DevWalletError(ErrorCode.MISSING_VERIFIED_HEADER, `missing verified header for block height ${bump.blockHeight}`);
      }
      const merkleRoot = bump.verifyAgainstHeader(txid, header);
      verifiedBumps.add(entry.bumpIndex);
      if (txid === subject) {
        subjectMined = { height: header.height, merkleRoot };
      }
      visiting.delete(txid);
      verified.add(txid);
      return;
    }

    if (!entry.tx.isFinal()) {
      throw new DevWalletError(ErrorCode.TX_NOT_FINAL, `unconfirmed tx ${txid} is not final (BRC-67)`);
    }
    if (entry.tx.inputs.length === 0) {
      throw new DevWalletError(ErrorCode.INCOMPLETE_ANCESTRY, `unproven tx ${txid} has no inputs`);
    }
    if (entry.tx.outputs.length === 0) {
      throw new DevWalletError(ErrorCode.INCOMPLETE_ANCESTRY, `unproven tx ${txid} has no outputs`);
    }

    const seenInputs = new Set();
    let totalIn = 0;
    for (let vin = 0; vin < entry.tx.inputs.length; vin++) {
      const inp = entry.tx.inputs[vin];
      const prevId = normalizeTxid(inp.prevTxid);
      const opKey = `${prevId}.${inp.prevVout}`;
      if (seenInputs.has(opKey)) {
        throw new DevWalletError(ErrorCode.DUPLICATE_INPUT, `duplicate input ${opKey} at vin ${vin} in ${txid}`);
      }
      seenInputs.add(opKey);
      dfs(prevId);
      const parent = beef.findTx(prevId);
      if (!parent) {
        throw new DevWalletError(ErrorCode.INCOMPLETE_ANCESTRY, `missing parent body ${prevId} for input ${vin} of ${txid}`);
      }
      const prevOut = parent.outputs[inp.prevVout];
      if (!prevOut) {
        throw new DevWalletError(ErrorCode.OUT_OF_RANGE_VOUT, `input ${vin} references out-of-range vout ${inp.prevVout} on ${prevId}`);
      }
      totalIn += prevOut.satoshis;
      if (!Number.isSafeInteger(totalIn)) {
        throw new DevWalletError(ErrorCode.INVALID_VALUE_CONSERVATION, `input satoshis overflow in ${txid}`);
      }
      if (isStandardP2pkhScript(prevOut.lockingScript)) {
        const ok = verifyP2pkhInput(entry.tx, vin, prevOut.lockingScript, prevOut.satoshis);
        if (!ok) {
          throw new DevWalletError(ErrorCode.INVALID_SIGNATURE, `input ${vin} of ${txid} failed P2PKH signature verification`);
        }
      }
    }

    let totalOut = 0;
    for (const out of entry.tx.outputs) {
      totalOut += out.satoshis;
      if (!Number.isSafeInteger(totalOut)) {
        throw new DevWalletError(ErrorCode.INVALID_VALUE_CONSERVATION, `output satoshis overflow in ${txid}`);
      }
    }
    if (totalOut > totalIn) {
      throw new DevWalletError(ErrorCode.INVALID_VALUE_CONSERVATION, `tx ${txid} outputs (${totalOut}) exceed inputs (${totalIn})`);
    }

    visiting.delete(txid);
    verified.add(txid);
  };

  dfs(subject);

  if (options.rejectedTxids && options.rejectedTxids.length) {
    const rej = new Set(options.rejectedTxids.map((s) => String(s).trim().toLowerCase()));
    for (const txid of beef.txs.keys()) {
      if (rej.has(txid)) {
        throw new DevWalletError(ErrorCode.REJECTED_ANCESTOR, `BEEF contains previously rejected transaction ${txid}`);
      }
    }
  }

  return {
    subjectTxid: subject,
    minedBlockHeight: subjectMined?.height ?? null,
    minedMerkleRoot: subjectMined?.merkleRoot ?? null,
    verifiedTxCount: verified.size,
    verifiedBumpCount: verifiedBumps.size,
  };
}
