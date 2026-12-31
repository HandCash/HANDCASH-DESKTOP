// Copyright HandCash. Licensed under the Apache License, Version 2.0.
// Unified crypto backend: loads compiled Rust WASM (`wasm/handcash_dev_wallet_wasm.js`)
// automatically when available, with a spec-identical pure-Node 22 backend fallback.

import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { createRequire } from 'node:module';
import { DevWalletError, ErrorCode } from '../errors.mjs';
import {
  BRC29_PROTOCOL,
  BRC104_AUTH_VERSION,
  PEERPAY_PROTOCOL,
  KeyDeriver,
  buildBrc29SettlementUri,
  bytesToHex,
  hexToBytes,
  p2pkhAddressFromPubkey,
  p2pkhLockingScriptFromPubkey,
  parsePrivateKey,
  publicKeyFromPrivate,
  sha256,
  signEcdsaCompact,
} from './secp256k1.mjs';
import {
  Beef,
  DEFAULT_SAT_PER_KB,
  buildAndSignP2pkhTx,
  checkpointsForNetwork,
  verifyBeefSpv,
  verifyHeaderPow,
} from './beef.mjs';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const WASM_ENTRY = path.resolve(__dirname, '../../wasm/handcash_dev_wallet_wasm.js');

function unwrapWasmEnvelope(rawJson) {
  const parsed = JSON.parse(rawJson);
  if (!parsed.ok) {
    throw new DevWalletError(
      parsed.error?.code || ErrorCode.SPV_VERIFICATION_FAILED,
      parsed.error?.message || 'WASM call failed',
    );
  }
  return parsed.data;
}

function createWasmBackend(wasm) {
  return {
    kind: 'wasm',
    deriveIdentity(privateKey, network = 'mainnet') {
      return unwrapWasmEnvelope(wasm.derive_identity_key_json(JSON.stringify({ privateKey, network })));
    },
    deriveBrc29PaymentScript(req) {
      return unwrapWasmEnvelope(wasm.derive_brc29_payment_script_json(JSON.stringify(req)));
    },
    verifyBeefSpv(req) {
      return unwrapWasmEnvelope(wasm.verify_beef_spv_json(JSON.stringify(req)));
    },
    verifyIncomingPayment(req) {
      return unwrapWasmEnvelope(wasm.verify_incoming_payment_json(JSON.stringify(req)));
    },
    buildBrc29Payout(req) {
      return unwrapWasmEnvelope(wasm.build_brc29_payout_json(JSON.stringify(req)));
    },
    encryptPeerPay(req) {
      return unwrapWasmEnvelope(wasm.encrypt_peerpay_message_json(JSON.stringify(req)));
    },
    decryptPeerPay(req) {
      const payload = typeof req.payload === 'string' ? req.payload : JSON.stringify(req.payload);
      return unwrapWasmEnvelope(wasm.decrypt_peerpay_message_json(JSON.stringify({ ...req, payload })));
    },
    deterministicPeerPayMessageId(req) {
      return unwrapWasmEnvelope(wasm.deterministic_peerpay_message_id_json(JSON.stringify(req))).messageId;
    },
    verifyBrc103InitialResponse(req) {
      return unwrapWasmEnvelope(wasm.verify_brc103_initial_response_json(JSON.stringify(req)));
    },
    signBrc104Request(req) {
      return unwrapWasmEnvelope(wasm.sign_brc104_request_json(JSON.stringify(req))).headers;
    },
    buildBrc33AuthHeaders(req) {
      return unwrapWasmEnvelope(wasm.build_brc33_auth_headers_json(JSON.stringify(req))).headers;
    },
    defaultCheckpoints(network = 'mainnet') {
      return unwrapWasmEnvelope(wasm.default_checkpoints_json(network));
    },
    generateSampleBeefFixtures() {
      return unwrapWasmEnvelope(wasm.generate_sample_beef_fixtures_json());
    },
  };
}

function writeBrc104VarInt(value) {
  if (value < 0) {
    const b = Buffer.alloc(9);
    b[0] = 0xff;
    b.writeBigInt64LE(BigInt(value), 1);
    return b;
  }
  if (value < 0xfd) return Buffer.from([value]);
  if (value <= 0xffff) {
    const b = Buffer.alloc(3);
    b[0] = 0xfd;
    b.writeUInt16LE(value, 1);
    return b;
  }
  if (value <= 0xffffffff) {
    const b = Buffer.alloc(5);
    b[0] = 0xfe;
    b.writeUInt32LE(value, 1);
    return b;
  }
  const b = Buffer.alloc(9);
  b[0] = 0xff;
  b.writeBigUInt64LE(BigInt(value), 1);
  return b;
}

function writeBrc104OptionalText(text) {
  if (!text) return writeBrc104VarInt(-1);
  const bytes = Buffer.from(text, 'utf8');
  return Buffer.concat([writeBrc104VarInt(bytes.length), bytes]);
}

export function serializeBrc104Request(requestId32, method, pathname, search, headers, bodyBuf) {
  const parts = [
    Buffer.from(requestId32),
    writeBrc104VarInt(Buffer.byteLength(method)),
    Buffer.from(method, 'utf8'),
    writeBrc104OptionalText(pathname || ''),
    writeBrc104OptionalText(search || ''),
  ];
  const sorted = (headers || [])
    .map(([k, v]) => [String(k).toLowerCase(), String(v)])
    .sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0));
  parts.push(writeBrc104VarInt(sorted.length));
  for (const [k, v] of sorted) {
    const kb = Buffer.from(k, 'utf8');
    const vb = Buffer.from(v, 'utf8');
    parts.push(writeBrc104VarInt(kb.length), kb, writeBrc104VarInt(vb.length), vb);
  }
  if (!bodyBuf || bodyBuf.length === 0) {
    parts.push(writeBrc104VarInt(-1));
  } else {
    parts.push(writeBrc104VarInt(bodyBuf.length), Buffer.from(bodyBuf));
  }
  return Buffer.concat(parts);
}

export function createNodeBackend() {
  return {
    kind: 'node',
    deriveIdentity(privateKey, network = 'mainnet') {
      const priv = parsePrivateKey(privateKey);
      const pub = publicKeyFromPrivate(priv);
      const testnet = String(network).toLowerCase().startsWith('test');
      return {
        identityKey: bytesToHex(pub),
        p2pkhAddress: p2pkhAddressFromPubkey(pub, testnet),
        lockingScriptHex: bytesToHex(p2pkhLockingScriptFromPubkey(pub)),
      };
    },
    deriveBrc29PaymentScript({ senderPrivateKey, recipientIdentityKey, derivationPrefix, derivationSuffix, network = 'mainnet' }) {
      const deriver = new KeyDeriver(senderPrivateKey);
      const keyId = `${String(derivationPrefix).trim()} ${String(derivationSuffix).trim()}`;
      const pub = deriver.derivePublicKey(BRC29_PROTOCOL, keyId, String(recipientIdentityKey).trim().toLowerCase(), false);
      const script = p2pkhLockingScriptFromPubkey(pub);
      const testnet = String(network).toLowerCase().startsWith('test');
      return {
        publicKeyHex: bytesToHex(pub),
        lockingScriptHex: bytesToHex(script),
        address: p2pkhAddressFromPubkey(pub, testnet),
      };
    },
    verifyBeefSpv({ beefBase64, subjectTxid, network = 'mainnet', headers = [], rejectedTxids = [], allowUnverifiedTestHeaders = false }) {
      const raw = Buffer.from(String(beefBase64 || '').trim(), 'base64');
      if (!raw.length) throw new DevWalletError(ErrorCode.BEEF_PARSE_ERROR, 'empty BEEF base64');
      return verifyBeefSpv(raw, { subjectTxid, network, headers, rejectedTxids, allowUnverifiedTestHeaders });
    },
    verifyIncomingPayment(req) {
      const raw = Buffer.from(String(req.beefBase64 || '').trim(), 'base64');
      if (!raw.length) throw new DevWalletError(ErrorCode.BEEF_PARSE_ERROR, 'empty BEEF base64');
      const beef = Beef.fromBytes(raw);
      const verified = verifyBeefSpv(beef, {
        subjectTxid: req.subjectTxid,
        network: req.network || 'mainnet',
        headers: req.headers || [],
        rejectedTxids: req.rejectedTxids || [],
        allowUnverifiedTestHeaders: Boolean(req.allowUnverifiedTestHeaders),
      });
      let expectedScript;
      if (req.expectedLockingScriptHex) {
        expectedScript = hexToBytes(req.expectedLockingScriptHex, 'expectedLockingScriptHex');
      } else if (req.recipientPrivateKey && req.senderIdentityKey && req.derivationPrefix && req.derivationSuffix) {
        const deriver = new KeyDeriver(req.recipientPrivateKey);
        const keyId = `${String(req.derivationPrefix).trim()} ${String(req.derivationSuffix).trim()}`;
        const pub = deriver.derivePublicKey(BRC29_PROTOCOL, keyId, String(req.senderIdentityKey).trim().toLowerCase(), true);
        expectedScript = p2pkhLockingScriptFromPubkey(pub);
      } else {
        throw new DevWalletError(
          ErrorCode.INVALID_PARAM,
          'supply expectedLockingScriptHex or (recipientPrivateKey, senderIdentityKey, derivationPrefix, derivationSuffix)',
        );
      }
      const tx = beef.findTx(verified.subjectTxid);
      if (!tx) throw new DevWalletError(ErrorCode.INCOMPLETE_ANCESTRY, 'subject tx missing from BEEF');
      const minSats = req.minSatoshis ?? 1;
      let matched = null;
      if (req.expectedOutputIndex !== undefined && req.expectedOutputIndex !== null) {
        const o = tx.outputs[req.expectedOutputIndex];
        if (o && o.lockingScript.equals(expectedScript) && o.satoshis >= minSats) {
          matched = { vout: req.expectedOutputIndex, satoshis: o.satoshis };
        }
      } else {
        for (let idx = 0; idx < tx.outputs.length; idx++) {
          const o = tx.outputs[idx];
          if (o.lockingScript.equals(expectedScript) && o.satoshis >= minSats) {
            matched = { vout: idx, satoshis: o.satoshis };
            break;
          }
        }
      }
      if (!matched) {
        throw new DevWalletError(ErrorCode.OUTPUT_MISMATCH, 'no output in verified tx matches expected script and minimum satoshis');
      }
      const normalizedAtomic = beef.toAtomicBytes(verified.subjectTxid);
      return {
        verified,
        txid: verified.subjectTxid,
        vout: matched.vout,
        satoshis: matched.satoshis,
        lockingScriptHex: bytesToHex(expectedScript),
        atomicBeefBase64: normalizedAtomic.toString('base64'),
      };
    },
    buildBrc29Payout(req) {
      if (!Number.isInteger(req.satoshis) || req.satoshis <= 0) {
        throw new DevWalletError(ErrorCode.INVALID_PARAM, 'satoshis must be a positive integer');
      }
      if (!Array.isArray(req.inputs) || req.inputs.length === 0) {
        throw new DevWalletError(ErrorCode.INSUFFICIENT_FUNDS, 'no spendable inputs provided');
      }
      const deriver = new KeyDeriver(req.senderPrivateKey);
      const senderIk = deriver.identityKeyHex;
      const recipientIk = String(req.recipientIdentityKey || '').trim().toLowerCase();
      const dp = String(req.derivationPrefix || '').trim();
      const ds = String(req.derivationSuffix || '').trim();
      const payPub = deriver.derivePublicKey(BRC29_PROTOCOL, `${dp} ${ds}`, recipientIk, false);
      const payScript = p2pkhLockingScriptFromPubkey(payPub);

      let changeScript;
      let changeDp = null;
      let changeDs = null;
      if (req.changeDerivationPrefix && req.changeDerivationSuffix) {
        changeDp = String(req.changeDerivationPrefix).trim();
        changeDs = String(req.changeDerivationSuffix).trim();
        const cPub = deriver.derivePublicKey(BRC29_PROTOCOL, `${changeDp} ${changeDs}`, 'self', true);
        changeScript = p2pkhLockingScriptFromPubkey(cPub);
      } else {
        changeScript = p2pkhLockingScriptFromPubkey(deriver.identityKeyBytes);
      }

      const mergedBeef = new Beef();
      const signingInputs = [];
      for (const inp of req.inputs) {
        const parsed = Beef.fromBytes(Buffer.from(String(inp.beefBase64).trim(), 'base64'));
        mergedBeef.mergeBeef(parsed);
        let privkey = deriver.rootBytes;
        if (inp.derivationPrefix && inp.derivationSuffix) {
          const cp = inp.senderIdentityKey && inp.senderIdentityKey.toLowerCase() !== senderIk
            ? inp.senderIdentityKey.toLowerCase()
            : 'self';
          privkey = deriver.derivePrivateKey(BRC29_PROTOCOL, `${inp.derivationPrefix} ${inp.derivationSuffix}`, cp);
        }
        signingInputs.push({
          prevTxid: String(inp.txid).trim().toLowerCase(),
          prevVout: Number(inp.vout),
          satoshis: Number(inp.satoshis),
          lockingScript: hexToBytes(inp.lockingScriptHex, 'lockingScriptHex'),
          privkey,
        });
      }

      const feeRate = Math.max(1, Number(req.feeRateSatPerKb || DEFAULT_SAT_PER_KB));
      const { tx, feeSats, changeSats } = buildAndSignP2pkhTx(
        signingInputs,
        [{ satoshis: req.satoshis, lockingScript: payScript }],
        changeScript,
        feeRate,
      );
      const rawTx = tx.toBytes();
      const txid = mergedBeef.mergeRawTx(rawTx);
      mergedBeef.linkMatchingBumps();
      const pruned = mergedBeef.pruneForRoots([txid]);
      const atomicBeef = pruned.toAtomicBytes(txid);
      const efBytes = pruned.efBytesFor(txid);

      if (!req.skipSelfSpv) {
        verifyBeefSpv(atomicBeef, {
          subjectTxid: txid,
          network: req.network || 'mainnet',
          headers: req.headers || [],
          allowUnverifiedTestHeaders: Boolean(req.allowUnverifiedTestHeaders),
        });
      }

      const brc29Uri = buildBrc29SettlementUri({
        payeeIdentityKey: recipientIk,
        senderIdentityKey: senderIk,
        txid,
        derivationPrefix: dp,
        derivationSuffix: ds,
        outputIndex: 0,
        satoshis: req.satoshis,
      });

      return {
        txid,
        outputIndex: 0,
        satoshis: req.satoshis,
        feeSatoshis: feeSats,
        atomicBeefBytes: atomicBeef.length,
        atomicBeefBase64: atomicBeef.toString('base64'),
        efHex: bytesToHex(efBytes),
        rawTxHex: bytesToHex(rawTx),
        brc29Uri,
        remittance: {
          protocol: 'brc29',
          senderIdentityKey: senderIk,
          recipientIdentityKey: recipientIk,
          derivationPrefix: dp,
          derivationSuffix: ds,
          outputIndex: 0,
          satoshis: req.satoshis,
          brc29Uri,
        },
        changeOutput: changeSats !== null
          ? {
              vout: 1,
              satoshis: changeSats,
              lockingScriptHex: bytesToHex(changeScript),
              derivationPrefix: changeDp,
              derivationSuffix: changeDs,
            }
          : null,
      };
    },
    encryptPeerPay({ privateKey, counterpartyIdentityKey, payload }) {
      const deriver = new KeyDeriver(privateKey);
      const ct = deriver.encrypt(PEERPAY_PROTOCOL, '1', String(counterpartyIdentityKey).trim().toLowerCase(), Buffer.from(payload, 'utf8'));
      return { encryptedMessage: ct.toString('base64') };
    },
    decryptPeerPay({ privateKey, counterpartyIdentityKey, payload }) {
      const parsed = typeof payload === 'string' ? JSON.parse(payload) : payload;
      if (!parsed?.encryptedMessage) {
        throw new DevWalletError(ErrorCode.INVALID_PARAM, 'missing encryptedMessage field');
      }
      const deriver = new KeyDeriver(privateKey);
      const pt = deriver.decrypt(
        PEERPAY_PROTOCOL,
        '1',
        String(counterpartyIdentityKey).trim().toLowerCase(),
        Buffer.from(parsed.encryptedMessage, 'base64'),
      );
      return { plaintext: pt.toString('utf8') };
    },
    deterministicPeerPayMessageId({ senderIdentityKey, recipientIdentityKey, txid, outputIndex, messageBox }) {
      const jsonKey = JSON.stringify([
        'peerpay-notice-v1',
        String(senderIdentityKey).trim().toLowerCase(),
        String(recipientIdentityKey).trim().toLowerCase(),
        String(txid).trim().toLowerCase(),
        Number(outputIndex),
        String(messageBox).trim(),
      ]);
      return bytesToHex(sha256(Buffer.from(jsonKey, 'utf8')));
    },
    verifyBrc103InitialResponse({ privateKey, clientNonceBase64, initialResponse }) {
      if (initialResponse?.version !== BRC104_AUTH_VERSION || initialResponse?.messageType !== 'initialResponse') {
        throw new DevWalletError(ErrorCode.AUTH_FAILED, 'invalid BRC-103 initialResponse');
      }
      const peerIk = String(initialResponse.identityKey || '').trim().toLowerCase();
      const serverNonce = String(initialResponse.initialNonce || '').trim();
      if (!peerIk || !serverNonce || String(initialResponse.yourNonce || '').trim() !== String(clientNonceBase64).trim()) {
        throw new DevWalletError(ErrorCode.AUTH_FAILED, 'BRC-103 nonce or identityKey mismatch');
      }
      const sigDer = hexToBytes(String(initialResponse.signature || ''), 'signature');
      const preimage = Buffer.concat([
        Buffer.from(clientNonceBase64, 'base64'),
        Buffer.from(serverNonce, 'base64'),
      ]);
      const deriver = new KeyDeriver(privateKey);
      const ok = deriver.verifySignature([2, 'auth message signature'], `${clientNonceBase64} ${serverNonce}`, peerIk, false, preimage, sigDer);
      if (!ok) {
        throw new DevWalletError(ErrorCode.AUTH_FAILED, 'BRC-103 handshake signature verification failed');
      }
      return { peerIdentityKey: peerIk, peerNonce: serverNonce };
    },
    signBrc104Request({ privateKey, peerIdentityKey, peerNonce, requestNonce, requestIdBase64, method, pathname, search = '', headers = [], bodyBase64 = '' }) {
      const deriver = new KeyDeriver(privateKey);
      const reqId = Buffer.from(requestIdBase64, 'base64');
      const bodyBuf = bodyBase64 ? Buffer.from(bodyBase64, 'base64') : Buffer.alloc(0);
      const payload = serializeBrc104Request(reqId, method, pathname, search, headers, bodyBuf);
      const sigDer = deriver.createSignature([2, 'auth message signature'], `${requestNonce} ${peerNonce}`, String(peerIdentityKey).trim().toLowerCase(), payload);
      return {
        'x-bsv-auth-version': BRC104_AUTH_VERSION,
        'x-bsv-auth-identity-key': deriver.identityKeyHex,
        'x-bsv-auth-nonce': requestNonce,
        'x-bsv-auth-your-nonce': peerNonce,
        'x-bsv-auth-signature': bytesToHex(sigDer),
        'x-bsv-auth-request-id': requestIdBase64,
      };
    },
    buildBrc33AuthHeaders({ privateKey, method, messageBox, timestampMs, nonceHex }) {
      const priv = parsePrivateKey(privateKey);
      const ik = bytesToHex(publicKeyFromPrivate(priv));
      const pre = `BRC-33-lite\n${method}\n${String(messageBox).trim()}\n${timestampMs}`;
      const aPre = `BRC-103-identity\n${method}\n${String(messageBox).trim()}\n${timestampMs}\n${nonceHex}`;
      return {
        'X-BRC33-Identity': ik,
        'X-BRC33-Timestamp': String(timestampMs),
        'X-BRC33-Signature': bytesToHex(signEcdsaCompact(priv, Buffer.from(pre, 'utf8'))),
        'X-BRC103-Identity': ik,
        'X-BRC103-Timestamp': String(timestampMs),
        'X-BRC103-Nonce': nonceHex,
        'X-BRC103-Signature': bytesToHex(signEcdsaCompact(priv, Buffer.from(aPre, 'utf8'))),
      };
    },
    defaultCheckpoints(network = 'mainnet') {
      return checkpointsForNetwork(network);
    },
    verifyHeaderPow(header) {
      verifyHeaderPow(header);
      return true;
    },
  };
}

export function loadCryptoBackend(mode = 'auto') {
  if (mode === 'node') return createNodeBackend();
  if (fs.existsSync(WASM_ENTRY)) {
    const req = createRequire(import.meta.url);
    const wasm = req(WASM_ENTRY);
    return createWasmBackend(wasm);
  }
  if (mode === 'wasm') {
    throw new DevWalletError(
      ErrorCode.WASM_UNAVAILABLE,
      `WASM bundle not found at ${WASM_ENTRY}. Run scripts/build-dev-wallet-wasm.sh first.`,
    );
  }
  return createNodeBackend();
}
