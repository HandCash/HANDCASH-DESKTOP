// Copyright HandCash. Licensed under the Apache License, Version 2.0.
// Configurable BSV transaction broadcasters mirroring `handcash-net/src/broadcast.rs`
// and `handcash-primitives/src/rejection.rs`. Always returns `accepted`, `rejected`, or `unknown`.

import { Beef } from './crypto/beef.mjs';
import { bytesToHex } from './crypto/secp256k1.mjs';

export const ARCADE_V2_MAIN = 'https://arcade-v2-us-1.bsvblockchain.tech';
export const ARCADE_V2_TEST = 'https://arcade-v2-testnet-us-1.bsvblockchain.tech';
export const BITAILS_BROADCAST_URL = 'https://api.bitails.io/tx/broadcast';
export const WOC_MAIN_BROADCAST_URL = 'https://api.whatsonchain.com/v1/bsv/main/tx/raw';
export const WOC_TEST_BROADCAST_URL = 'https://api.whatsonchain.com/v1/bsv/test/tx/raw';

export function isTransientReason(reason) {
  const lower = String(reason || '').toLowerCase();
  return (
    lower.includes('timeout') ||
    lower.includes('temporar') ||
    lower.includes('rate limit') ||
    lower.includes('too many requests') ||
    lower.includes('busy') ||
    lower.includes('syncing') ||
    lower.includes('unreachable') ||
    lower.includes('connection refused') ||
    lower.includes('econnreset') ||
    lower.includes('internal server error') ||
    lower.includes('bad gateway') ||
    lower.includes('service unavailable') ||
    lower.includes('gateway timeout') ||
    lower.includes('try again')
  );
}

export function isDoubleSpendReason(reason) {
  const lower = String(reason || '').toLowerCase();
  return (
    lower.includes('double_spend') ||
    lower.includes('double-spend') ||
    lower.includes('double spend') ||
    lower.includes('txn-mempool-conflict') ||
    lower.includes('missing-inputs') ||
    lower.includes('missing inputs') ||
    lower.includes('inputs-missingorspent') ||
    lower.includes('competing')
  );
}

export function isPermanentConsensusReason(reason) {
  const lower = String(reason || '').toLowerCase();
  return (
    isDoubleSpendReason(lower) ||
    lower.includes('mandatory-script-verify-flag-failed') ||
    lower.includes('bad-txns-') ||
    lower.includes('non-mandatory-script-verify-flag') ||
    lower.includes('script failed') ||
    lower.includes('invalid signature') ||
    lower.includes('insufficient priority') ||
    lower.includes('oversized')
  );
}

function parseArcadeJson(text) {
  try { return JSON.parse(text); } catch { return null; }
}

export function classifyArcadeResponse(statusCode, bodyText, provider = 'arcade') {
  const parsed = parseArcadeJson(bodyText);
  const txStatus = String(parsed?.txStatus || parsed?.status || '').toUpperCase();
  const detail = String(parsed?.detail || parsed?.extraInfo || parsed?.message || parsed?.title || bodyText || '').trim();
  const conflictTxid = Array.isArray(parsed?.competingTxs) && parsed.competingTxs[0]
    ? String(parsed.competingTxs[0]).toLowerCase()
    : null;

  if (statusCode >= 200 && statusCode < 300) {
    if (txStatus === 'REJECTED' || txStatus === 'DOUBLE_SPEND_ATTEMPTED' || txStatus === 'INVALID') {
      if (isTransientReason(detail) && !conflictTxid && txStatus !== 'DOUBLE_SPEND_ATTEMPTED') {
        return { status: 'unknown', provider, statusCode, reason: detail || txStatus };
      }
      return {
        status: 'rejected',
        provider,
        statusCode,
        reason: detail || txStatus,
        permanent: Boolean(conflictTxid || txStatus === 'DOUBLE_SPEND_ATTEMPTED' || isPermanentConsensusReason(detail)),
        conflictTxid,
        conflictOutpoints: [],
      };
    }
    return { status: 'accepted', provider, statusCode, txStatus: txStatus || 'ACCEPTED' };
  }
  if (statusCode === 429 || statusCode >= 500 || statusCode === 408) {
    return { status: 'unknown', provider, statusCode, reason: detail || `HTTP ${statusCode}` };
  }
  if (statusCode === 409 || statusCode === 460 || statusCode === 461 || statusCode === 465 || statusCode === 466 || statusCode === 467) {
    if (isTransientReason(detail) && !conflictTxid) {
      return { status: 'unknown', provider, statusCode, reason: detail || `HTTP ${statusCode}` };
    }
    return {
      status: 'rejected',
      provider,
      statusCode,
      reason: detail || `HTTP ${statusCode}`,
      permanent: Boolean(conflictTxid || isPermanentConsensusReason(detail)),
      conflictTxid,
      conflictOutpoints: [],
    };
  }
  if (detail.toLowerCase().includes('already in mempool') || detail.toLowerCase().includes('txn-already-known')) {
    return { status: 'accepted', provider, statusCode, txStatus: 'ALREADY_KNOWN' };
  }
  if (isPermanentConsensusReason(detail)) {
    return {
      status: 'rejected',
      provider,
      statusCode,
      reason: detail,
      permanent: true,
      conflictTxid,
      conflictOutpoints: [],
    };
  }
  return { status: 'unknown', provider, statusCode, reason: detail || `HTTP ${statusCode}` };
}

export function arcadeBroadcaster(opts = {}) {
  const testnet = Boolean(opts.testnet);
  const baseUrl = String(opts.url || (testnet ? ARCADE_V2_TEST : ARCADE_V2_MAIN)).replace(/[/]+$/, '');
  const fetchImpl = opts.fetch || globalThis.fetch;
  const timeoutMs = opts.timeoutMs ?? 30_000;
  const name = opts.name || (testnet ? 'arcade-testnet' : 'arcade');
  const apiKey = opts.apiKey || null;

  async function postEf(efHex) {
    const headers = { 'Content-Type': 'application/json' };
    if (apiKey) headers.Authorization = `Bearer ${apiKey}`;
    try {
      const res = await fetchImpl(`${baseUrl}/tx`, {
        method: 'POST',
        headers,
        body: JSON.stringify({ rawTx: efHex }),
        signal: AbortSignal.timeout(timeoutMs),
      });
      const text = await res.text();
      return classifyArcadeResponse(res.status, text, name);
    } catch (err) {
      return { status: 'unknown', provider: name, reason: err?.message || 'arcade unreachable' };
    }
  }

  return {
    name,
    async broadcast({ atomicBeef, txid }) {
      const beef = Beef.fromBytes(atomicBeef);
      const order = beef.topologicalOrder();
      for (const id of order) {
        const entry = beef.txs.get(id);
        if (!entry || entry.bumpIndex !== null || !entry.tx) continue;
        let efHex;
        try {
          efHex = bytesToHex(beef.efBytesFor(id));
        } catch {
          if (id === txid) {
            return { status: 'unknown', provider: name, reason: 'cannot assemble EF for subject' };
          }
          continue;
        }
        const v = await postEf(efHex);
        if (id === txid) return v;
        if (v.status === 'rejected' && v.permanent) {
          return {
            status: 'rejected',
            provider: name,
            statusCode: v.statusCode,
            reason: `Blocked by rejected ancestor ${id.slice(0, 12)}: ${v.reason}`,
            permanent: true,
            conflictTxid: v.conflictTxid ?? null,
            conflictOutpoints: v.conflictOutpoints || [],
          };
        }
      }
      return { status: 'unknown', provider: name, reason: 'subject tx not broadcastable' };
    },
    async queryStatus(txid) {
      const headers = {};
      if (apiKey) headers.Authorization = `Bearer ${apiKey}`;
      try {
        const res = await fetchImpl(`${baseUrl}/tx/${String(txid).toLowerCase()}`, {
          method: 'GET',
          headers,
          signal: AbortSignal.timeout(15_000),
        });
        if (!res.ok) return { status: 'unknown', provider: name, statusCode: res.status };
        const text = await res.text();
        const parsed = parseArcadeJson(text);
        const txStatus = String(parsed?.txStatus || '').toUpperCase();
        if (['MINED', 'SEEN_ON_NETWORK', 'ACCEPTED_BY_NETWORK', 'SENT_TO_NETWORK', 'STORED'].includes(txStatus)) {
          return { status: 'accepted', provider: name, txStatus, blockHeight: parsed?.blockHeight ?? null };
        }
        if (['REJECTED', 'DOUBLE_SPEND_ATTEMPTED', 'INVALID'].includes(txStatus)) {
          return {
            status: 'rejected',
            provider: name,
            txStatus,
            reason: String(parsed?.extraInfo || parsed?.detail || txStatus),
            permanent: true,
            conflictTxid: parsed?.competingTxs?.[0] ?? null,
          };
        }
        return { status: 'unknown', provider: name, txStatus: txStatus || 'UNKNOWN' };
      } catch (err) {
        return { status: 'unknown', provider: name, reason: err?.message || 'query failed' };
      }
    },
  };
}

export function bitailsBroadcaster(opts = {}) {
  const url = opts.url || BITAILS_BROADCAST_URL;
  const fetchImpl = opts.fetch || globalThis.fetch;
  const timeoutMs = opts.timeoutMs ?? 20_000;
  const name = opts.name || 'bitails';
  return {
    name,
    async broadcast({ atomicBeef, txid }) {
      const beef = Beef.fromBytes(atomicBeef);
      const order = beef.topologicalOrder();
      let last = { status: 'unknown', provider: name, reason: 'no unproven tx' };
      for (const id of order) {
        const entry = beef.txs.get(id);
        if (!entry || entry.bumpIndex !== null || !entry.tx) continue;
        try {
          const res = await fetchImpl(url, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ raw: bytesToHex(entry.tx.toBytes()) }),
            signal: AbortSignal.timeout(timeoutMs),
          });
          const text = await res.text();
          const lower = text.toLowerCase();
          if (res.ok && !lower.includes('error')) {
            last = { status: 'accepted', provider: name, statusCode: res.status };
          } else if (lower.includes('already in') || lower.includes('already known')) {
            last = { status: 'accepted', provider: name, statusCode: res.status };
          } else if (res.status === 429 || res.status >= 500 || isTransientReason(text)) {
            last = { status: 'unknown', provider: name, statusCode: res.status, reason: text || `HTTP ${res.status}` };
          } else if (isPermanentConsensusReason(text)) {
            last = { status: 'rejected', provider: name, statusCode: res.status, reason: text, permanent: true };
          } else {
            last = { status: 'unknown', provider: name, statusCode: res.status, reason: text || `HTTP ${res.status}` };
          }
        } catch (err) {
          last = { status: 'unknown', provider: name, reason: err?.message || 'bitails unreachable' };
        }
        if (id === txid) return last;
      }
      return last;
    },
  };
}

export function wocBroadcaster(opts = {}) {
  const testnet = Boolean(opts.testnet);
  const url = opts.url || (testnet ? WOC_TEST_BROADCAST_URL : WOC_MAIN_BROADCAST_URL);
  const fetchImpl = opts.fetch || globalThis.fetch;
  const timeoutMs = opts.timeoutMs ?? 20_000;
  const name = opts.name || (testnet ? 'woc-testnet' : 'woc');
  return {
    name,
    async broadcast({ atomicBeef, txid }) {
      const beef = Beef.fromBytes(atomicBeef);
      const order = beef.topologicalOrder();
      let last = { status: 'unknown', provider: name, reason: 'no unproven tx' };
      for (const id of order) {
        const entry = beef.txs.get(id);
        if (!entry || entry.bumpIndex !== null || !entry.tx) continue;
        try {
          const res = await fetchImpl(url, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ txhex: bytesToHex(entry.tx.toBytes()) }),
            signal: AbortSignal.timeout(timeoutMs),
          });
          const text = await res.text();
          const lower = text.toLowerCase();
          if (res.ok) {
            last = { status: 'accepted', provider: name, statusCode: res.status };
          } else if (lower.includes('already in') || lower.includes('already known')) {
            last = { status: 'accepted', provider: name, statusCode: res.status };
          } else if (res.status === 429 || res.status >= 500 || isTransientReason(text)) {
            last = { status: 'unknown', provider: name, statusCode: res.status, reason: text || `HTTP ${res.status}` };
          } else if (isPermanentConsensusReason(text)) {
            last = { status: 'rejected', provider: name, statusCode: res.status, reason: text, permanent: true };
          } else {
            last = { status: 'unknown', provider: name, statusCode: res.status, reason: text || `HTTP ${res.status}` };
          }
        } catch (err) {
          last = { status: 'unknown', provider: name, reason: err?.message || 'woc unreachable' };
        }
        if (id === txid) return last;
      }
      return last;
    },
  };
}

export function customBroadcaster({ name = 'custom', broadcast, queryStatus = undefined }) {
  return { name, broadcast, queryStatus };
}

export class CompositeBroadcaster {
  constructor(providers, options = {}) {
    this.providers = providers;
    this.strategy = options.strategy || 'untilSuccess';
  }

  async broadcast(payload) {
    const attempts = [];
    let accepted = null;
    let firstRejected = null;
    let lastUnknown = null;
    for (const p of this.providers) {
      let res;
      try {
        res = await p.broadcast(payload);
      } catch (err) {
        res = { status: 'unknown', provider: p.name, reason: err?.message || 'broadcaster threw' };
      }
      const normalized = { provider: p.name, ...res };
      attempts.push(normalized);
      if (normalized.status === 'accepted') {
        accepted = normalized;
        if (this.strategy === 'untilSuccess') {
          return { ...normalized, attempts };
        }
      } else if (normalized.status === 'rejected' && !firstRejected) {
        firstRejected = normalized;
      } else if (normalized.status === 'unknown') {
        lastUnknown = normalized;
      }
    }
    if (accepted) return { ...accepted, attempts };
    // Only report rejected when no provider accepted AND no provider returned retryable unknown unless all rejected.
    if (firstRejected && !lastUnknown) {
      return { ...firstRejected, attempts };
    }
    if (firstRejected && firstRejected.permanent) {
      return { ...firstRejected, attempts };
    }
    return {
      status: 'unknown',
      provider: lastUnknown?.provider || firstRejected?.provider || 'none',
      reason: lastUnknown?.reason || firstRejected?.reason || 'broadcasters unreachable',
      attempts,
    };
  }

  async queryStatus(txid) {
    for (const p of this.providers) {
      if (typeof p.queryStatus !== 'function') continue;
      const res = await p.queryStatus(txid);
      if (res && res.status !== 'unknown') return res;
    }
    return { status: 'unknown' };
  }
}

export function defaultBroadcasters({ testnet = false, fetch = undefined } = {}) {
  const list = [arcadeBroadcaster({ testnet, fetch })];
  if (!testnet) list.push(bitailsBroadcaster({ fetch }));
  list.push(wocBroadcaster({ testnet, fetch }));
  return list;
}
