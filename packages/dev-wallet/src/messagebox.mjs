// Copyright HandCash. Licensed under the Apache License, Version 2.0.
// PeerPay (`payment_inbox`) BRC-33 messagebox delivery, BRC-103/104 mutual auth,
// BRC-2 `[1, "messagebox"]` encryption, and wallet-signed `payment_receipts` verification.

import crypto from 'node:crypto';
import { DevWalletError, ErrorCode } from './errors.mjs';
import { BRC104_AUTH_VERSION, KeyDeriver, bytesToHex, hexToBytes } from './crypto/secp256k1.mjs';

export const DEFAULT_HANDCASH_MESSAGEBOX_URL = 'https://handcash.io/services/v1/messagebox';
export const DEFAULT_LS_MESSAGEBOX_LOOKUP_URL = 'https://messagebox.babbage.systems/lookup';
export const MAX_INLINE_BEEF_BYTES = 160_000;
export const PAYMENT_RECEIPT_PROTOCOL = Object.freeze([2, 'payment receipt']);

function normalizeBaseUrl(raw) {
  const trimmed = String(raw || '').trim().replace(/[/]+$/, '');
  if (!trimmed) return DEFAULT_HANDCASH_MESSAGEBOX_URL;
  if (trimmed.endsWith('/messagebox')) return trimmed;
  return trimmed;
}

function canonicalReceiptPreimage({ version = 1, txid, outputIndex = 0, status, reason = '', acceptedAt }) {
  return Buffer.from(
    JSON.stringify([
      'handcash-payment-receipt-v1',
      Number(version),
      String(txid).trim().toLowerCase(),
      Number(outputIndex),
      String(status),
      String(reason || ''),
      Number(acceptedAt),
    ]),
    'utf8',
  );
}

export function signPaymentReceipt({
  recipientPrivateKey,
  senderIdentityKey,
  txid,
  outputIndex = 0,
  status,
  reason = undefined,
  acceptedAt = Date.now(),
}) {
  if (status !== 'accepted' && status !== 'rejected') {
    throw new DevWalletError(ErrorCode.INVALID_PARAM, 'receipt status must be accepted or rejected');
  }
  const deriver = new KeyDeriver(recipientPrivateKey);
  const normTxid = String(txid).trim().toLowerCase();
  const senderIk = String(senderIdentityKey).trim().toLowerCase();
  const preimage = canonicalReceiptPreimage({ version: 1, txid: normTxid, outputIndex, status, reason, acceptedAt });
  const sigDer = deriver.createSignature(PAYMENT_RECEIPT_PROTOCOL, `${normTxid}.${outputIndex}`, senderIk, preimage);
  return {
    version: 1,
    txid: normTxid,
    outputIndex: Number(outputIndex),
    status,
    ...(reason ? { reason } : {}),
    acceptedAt: Number(acceptedAt),
    recipientIdentityKey: deriver.identityKeyHex,
    signature: bytesToHex(sigDer),
  };
}

export function verifyPaymentReceipt({ senderPrivateKey, expectedRecipientIdentityKey, receipt }) {
  if (!receipt || receipt.version !== 1 || !receipt.txid || !receipt.signature) return false;
  const recipientIk = String(receipt.recipientIdentityKey || expectedRecipientIdentityKey || '').trim().toLowerCase();
  if (expectedRecipientIdentityKey && recipientIk !== String(expectedRecipientIdentityKey).trim().toLowerCase()) {
    return false;
  }
  if (receipt.status !== 'accepted' && receipt.status !== 'rejected') return false;
  try {
    const deriver = new KeyDeriver(senderPrivateKey);
    const normTxid = String(receipt.txid).trim().toLowerCase();
    const outIdx = Number(receipt.outputIndex ?? 0);
    const preimage = canonicalReceiptPreimage({
      version: receipt.version,
      txid: normTxid,
      outputIndex: outIdx,
      status: receipt.status,
      reason: receipt.reason,
      acceptedAt: receipt.acceptedAt,
    });
    return deriver.verifySignature(
      PAYMENT_RECEIPT_PROTOCOL,
      `${normTxid}.${outIdx}`,
      recipientIk,
      false,
      preimage,
      hexToBytes(receipt.signature, 'receiptSignature'),
    );
  } catch {
    return false;
  }
}

export class MessageboxClient {
  constructor({
    backend,
    defaultBaseUrl = DEFAULT_HANDCASH_MESSAGEBOX_URL,
    lookupUrl = DEFAULT_LS_MESSAGEBOX_LOOKUP_URL,
    enableLookup = false,
    fetch = undefined,
    timeoutMs = 15_000,
  }) {
    this.backend = backend;
    this.defaultBaseUrl = normalizeBaseUrl(defaultBaseUrl);
    this.lookupUrl = lookupUrl;
    this.enableLookup = enableLookup;
    this.fetch = fetch || globalThis.fetch;
    this.timeoutMs = timeoutMs;
    this.brc104Sessions = new Map();
  }

  async resolveHost(recipientIdentityKey, explicitUrl = undefined) {
    if (explicitUrl) return normalizeBaseUrl(explicitUrl);
    if (this.enableLookup && this.lookupUrl) {
      try {
        const res = await this.fetch(this.lookupUrl, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ service: 'ls_messagebox', query: { identityKey: recipientIdentityKey } }),
          signal: AbortSignal.timeout(4000),
        });
        if (res.ok) {
          const body = await res.json();
          const host = body?.host || body?.messagebox || body?.url || body?.outputs?.[0]?.host;
          if (typeof host === 'string' && host.startsWith('http')) {
            return normalizeBaseUrl(host);
          }
        }
      } catch {
        // fallback to defaultBaseUrl
      }
    }
    return this.defaultBaseUrl;
  }

  async #resolveAuth(privateKey, baseUrl) {
    const parsed = new URL(baseUrl);
    const origin = parsed.origin;
    const cached = this.brc104Sessions.get(origin);
    if (cached && Date.now() - cached.checkedAtMs < 15 * 60_000) {
      return cached;
    }
    const clientNonce = crypto.randomBytes(32).toString('base64');
    const id = this.backend.deriveIdentity(privateKey);
    try {
      const res = await this.fetch(`${origin}/.well-known/auth`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          version: BRC104_AUTH_VERSION,
          messageType: 'initialRequest',
          identityKey: id.identityKey,
          initialNonce: clientNonce,
        }),
        signal: AbortSignal.timeout(this.timeoutMs),
      });
      let json = null;
      try { json = await res.json(); } catch { json = null; }
      if (json && json.messageType === 'initialResponse') {
        if (!res.ok) {
          throw new DevWalletError(ErrorCode.AUTH_FAILED, `BRC-104 handshake returned HTTP ${res.status}`);
        }
        const session = this.backend.verifyBrc103InitialResponse({
          privateKey,
          clientNonceBase64: clientNonce,
          initialResponse: json,
        });
        const entry = { mode: 'brc104', session, checkedAtMs: Date.now() };
        this.brc104Sessions.set(origin, entry);
        return entry;
      }
    } catch (err) {
      if (err instanceof DevWalletError && err.code === ErrorCode.AUTH_FAILED) throw err;
    }
    const interim = { mode: 'legacy', checkedAtMs: Date.now() };
    this.brc104Sessions.set(origin, interim);
    return interim;
  }

  async postAuthenticated(privateKey, baseUrl, method, messageBox, bodyObj) {
    const url = `${baseUrl.replace(/[/]+$/, '')}/${method}`;
    const parsedUrl = new URL(url);
    const bodyBytes = Buffer.from(JSON.stringify(bodyObj), 'utf8');
    const auth = await this.#resolveAuth(privateKey, baseUrl);
    let headers = { 'Content-Type': 'application/json', Accept: 'application/json' };
    if (auth.mode === 'brc104') {
      const requestNonce = crypto.randomBytes(32).toString('base64');
      const requestIdBase64 = crypto.randomBytes(32).toString('base64');
      const authHeaders = this.backend.signBrc104Request({
        privateKey,
        peerIdentityKey: auth.session.peerIdentityKey,
        peerNonce: auth.session.peerNonce,
        requestNonce,
        requestIdBase64,
        method: 'POST',
        pathname: parsedUrl.pathname,
        search: parsedUrl.search,
        headers: [['content-type', 'application/json']],
        bodyBase64: bodyBytes.toString('base64'),
      });
      headers = { ...headers, ...authHeaders };
    } else {
      const legacyHeaders = this.backend.buildBrc33AuthHeaders({
        privateKey,
        method,
        messageBox,
        timestampMs: Date.now(),
        nonceHex: crypto.randomBytes(16).toString('hex'),
      });
      headers = { ...headers, ...legacyHeaders };
    }
    const res = await this.fetch(url, {
      method: 'POST',
      headers,
      body: bodyBytes,
      signal: AbortSignal.timeout(this.timeoutMs),
    });
    const text = await res.text();
    let json = null;
    try { json = JSON.parse(text); } catch { json = null; }
    return { status: res.status, json, text, url };
  }

  async deliverPeerPayNotice({
    privateKey,
    recipientIdentityKey,
    txid,
    outputIndex = 0,
    satoshis,
    derivationPrefix,
    derivationSuffix,
    atomicBeefBase64,
    note = undefined,
    messageboxUrl = undefined,
    encrypt = true,
  }) {
    const rawBytes = Buffer.from(atomicBeefBase64, 'base64').length;
    if (rawBytes > MAX_INLINE_BEEF_BYTES) {
      throw new DevWalletError(
        ErrorCode.PAYLOAD_TOO_LARGE,
        `AtomicBEEF (${rawBytes} bytes) exceeds PeerPay inline limit (${MAX_INLINE_BEEF_BYTES} bytes)`,
      );
    }
    const senderId = this.backend.deriveIdentity(privateKey).identityKey;
    const recipientIk = String(recipientIdentityKey).trim().toLowerCase();
    const messageId = this.backend.deterministicPeerPayMessageId({
      senderIdentityKey: senderId,
      recipientIdentityKey: recipientIk,
      txid,
      outputIndex,
      messageBox: 'payment_inbox',
    });
    const innerPayload = {
      customInstructions: { derivationPrefix, derivationSuffix },
      derivationPrefix,
      derivationSuffix,
      transaction: atomicBeefBase64,
      amount: satoshis,
      outputIndex,
      ...(note ? { note } : {}),
    };
    const bodyStr = encrypt
      ? JSON.stringify(this.backend.encryptPeerPay({
          privateKey,
          counterpartyIdentityKey: recipientIk,
          payload: JSON.stringify(innerPayload),
        }))
      : JSON.stringify(innerPayload);

    const host = await this.resolveHost(recipientIk, messageboxUrl);
    try {
      const res = await this.postAuthenticated(privateKey, host, 'sendMessage', 'payment_inbox', {
        message: {
          messageId,
          recipient: recipientIk,
          messageBox: 'payment_inbox',
          body: bodyStr,
        },
      });
      if (res.status >= 200 && res.status < 300) {
        return {
          relayStatus: 'queued',
          host,
          messageId,
          serverMessageId: res.json?.messageId || messageId,
          statusCode: res.status,
          deliveredAtMs: Date.now(),
        };
      }
      const retryable = res.status === 429 || res.status >= 500;
      return {
        relayStatus: retryable ? 'retryable' : 'failed',
        host,
        messageId,
        statusCode: res.status,
        error: res.json?.error || res.text || `HTTP ${res.status}`,
      };
    } catch (err) {
      return {
        relayStatus: 'retryable',
        host,
        messageId,
        error: err?.message || 'messagebox unreachable',
      };
    }
  }

  async sendPaymentReceipt({ recipientPrivateKey, senderIdentityKey, receipt, messageboxUrl = undefined }) {
    const host = await this.resolveHost(senderIdentityKey, messageboxUrl);
    const res = await this.postAuthenticated(recipientPrivateKey, host, 'sendMessage', 'payment_receipts', {
      message: {
        recipient: String(senderIdentityKey).trim().toLowerCase(),
        messageBox: 'payment_receipts',
        body: JSON.stringify(receipt),
      },
    });
    return { ok: res.status >= 200 && res.status < 300, status: res.status, host };
  }

  async pollPaymentReceipts({ privateKey, baseUrl = undefined }) {
    const host = normalizeBaseUrl(baseUrl || this.defaultBaseUrl);
    const res = await this.postAuthenticated(privateKey, host, 'listMessages', 'payment_receipts', {
      messageBox: 'payment_receipts',
    });
    if (res.status < 200 || res.status >= 300 || !Array.isArray(res.json?.messages)) {
      return [];
    }
    const verified = [];
    const ackIds = [];
    for (const msg of res.json.messages) {
      let bodyStr = msg.body;
      try {
        const parsed = JSON.parse(bodyStr);
        if (parsed?.encryptedMessage && msg.sender) {
          bodyStr = this.backend.decryptPeerPay({
            privateKey,
            counterpartyIdentityKey: msg.sender,
            payload: parsed,
          }).plaintext;
        }
        const receipt = JSON.parse(bodyStr);
        if (verifyPaymentReceipt({ senderPrivateKey: privateKey, expectedRecipientIdentityKey: msg.sender, receipt })) {
          verified.push({ messageId: msg.messageId, sender: msg.sender, receipt });
          if (msg.messageId) ackIds.push(msg.messageId);
        }
      } catch {
        // ignore malformed receipt
      }
    }
    if (ackIds.length) {
      await this.postAuthenticated(privateKey, host, 'acknowledgeMessage', 'payment_receipts', {
        messageBox: 'payment_receipts',
        messageIds: ackIds,
      });
    }
    return verified;
  }
}
