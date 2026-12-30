// Copyright HandCash. Licensed under the Apache License, Version 2.0.
// In-memory WalletStore implementation for unit tests, CI, and ephemeral runs.

import { DevWalletError, ErrorCode } from '../errors.mjs';

function clone(v) {
  return v === undefined ? undefined : JSON.parse(JSON.stringify(v));
}

export class MemoryWalletStore {
  constructor() {
    this.utxos = new Map();
    this.payouts = new Map();
    this.payoutIdByTxid = new Map();
    this.headers = new Map();
    this.rejectedTxs = new Map();
  }

  async upsertUtxo(utxo) {
    const outpoint = `${String(utxo.txid).toLowerCase()}.${Number(utxo.vout)}`;
    const existing = this.utxos.get(outpoint);
    if (existing && existing.spentByTxid) {
      return clone(existing);
    }
    const record = {
      outpoint,
      txid: String(utxo.txid).toLowerCase(),
      vout: Number(utxo.vout),
      satoshis: Number(utxo.satoshis),
      lockingScriptHex: String(utxo.lockingScriptHex).toLowerCase(),
      beefBase64: String(utxo.beefBase64),
      derivationPrefix: utxo.derivationPrefix ?? null,
      derivationSuffix: utxo.derivationSuffix ?? null,
      senderIdentityKey: utxo.senderIdentityKey ? String(utxo.senderIdentityKey).toLowerCase() : null,
      reservedByPayoutId: existing?.reservedByPayoutId ?? null,
      spentByTxid: existing?.spentByTxid ?? null,
      createdAtMs: existing?.createdAtMs ?? Date.now(),
    };
    this.utxos.set(outpoint, record);
    return clone(record);
  }

  async listSpendableUtxos() {
    return [...this.utxos.values()]
      .filter((u) => !u.spentByTxid && !u.reservedByPayoutId)
      .sort((a, b) => a.createdAtMs - b.createdAtMs || a.satoshis - b.satoshis)
      .map(clone);
  }

  async reserveUtxos(payoutId, outpoints) {
    for (const op of outpoints) {
      const u = this.utxos.get(op);
      if (!u || u.spentByTxid || (u.reservedByPayoutId && u.reservedByPayoutId !== payoutId)) {
        throw new DevWalletError(ErrorCode.INSUFFICIENT_FUNDS, `UTXO ${op} is no longer spendable`);
      }
    }
    for (const op of outpoints) {
      this.utxos.get(op).reservedByPayoutId = payoutId;
    }
  }

  async releaseReservations(payoutId) {
    for (const u of this.utxos.values()) {
      if (u.reservedByPayoutId === payoutId && !u.spentByTxid) {
        u.reservedByPayoutId = null;
      }
    }
  }

  async commitSignedPayout({ payout, spentOutpoints, changeUtxo }) {
    const existing = this.payouts.get(payout.payoutId);
    if (existing && existing.txid) {
      return clone(existing);
    }
    for (const op of spentOutpoints) {
      const u = this.utxos.get(op);
      if (!u || (u.spentByTxid && u.spentByTxid !== payout.txid)) {
        throw new DevWalletError(ErrorCode.INSUFFICIENT_FUNDS, `UTXO ${op} already spent`);
      }
    }
    for (const op of spentOutpoints) {
      const u = this.utxos.get(op);
      u.spentByTxid = payout.txid;
      u.reservedByPayoutId = null;
    }
    if (changeUtxo) {
      await this.upsertUtxo(changeUtxo);
    }
    const saved = clone(payout);
    this.payouts.set(saved.payoutId, saved);
    this.payoutIdByTxid.set(saved.txid, saved.payoutId);
    return clone(saved);
  }

  async getPayout(payoutId) {
    return clone(this.payouts.get(String(payoutId)) ?? null);
  }

  async getPayoutByTxid(txid) {
    const id = this.payoutIdByTxid.get(String(txid).toLowerCase());
    return id ? this.getPayout(id) : null;
  }

  async updatePayout(payoutId, patch) {
    const cur = this.payouts.get(String(payoutId));
    if (!cur) return null;
    const updated = { ...cur, ...clone(patch), updatedAtMs: Date.now() };
    this.payouts.set(String(payoutId), updated);
    return clone(updated);
  }

  async listPayouts(filter = {}) {
    let rows = [...this.payouts.values()];
    if (filter.broadcastStatus) {
      rows = rows.filter((p) => p.broadcast?.status === filter.broadcastStatus);
    }
    if (filter.relayStatus) {
      rows = rows.filter((p) => p.delivery?.relayStatus === filter.relayStatus);
    }
    if (filter.walletAcceptance) {
      rows = rows.filter((p) => p.delivery?.walletAcceptance === filter.walletAcceptance);
    }
    return rows.sort((a, b) => b.createdAtMs - a.createdAtMs).map(clone);
  }

  async upsertHeader(header) {
    this.headers.set(Number(header.height), clone(header));
  }

  async listHeaders() {
    return [...this.headers.values()].sort((a, b) => a.height - b.height).map(clone);
  }

  async getHeader(height) {
    return clone(this.headers.get(Number(height)) ?? null);
  }

  async markRejectedTx(txid, reason) {
    this.rejectedTxs.set(String(txid).toLowerCase(), String(reason || 'rejected'));
  }

  async listRejectedTxids() {
    return [...this.rejectedTxs.keys()];
  }

  async getBalance() {
    let spendableSatoshis = 0;
    let reservedSatoshis = 0;
    let utxoCount = 0;
    for (const u of this.utxos.values()) {
      if (u.spentByTxid) continue;
      utxoCount++;
      if (u.reservedByPayoutId) reservedSatoshis += u.satoshis;
      else spendableSatoshis += u.satoshis;
    }
    return {
      spendableSatoshis,
      reservedSatoshis,
      totalSatoshis: spendableSatoshis + reservedSatoshis,
      utxoCount,
    };
  }

  async close() {}
}
