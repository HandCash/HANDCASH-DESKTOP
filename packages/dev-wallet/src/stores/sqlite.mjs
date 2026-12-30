// Copyright HandCash. Licensed under the Apache License, Version 2.0.
// Persistent SQLite WalletStore built on Node 22's native `node:sqlite` (zero native addons).

import { DatabaseSync } from 'node:sqlite';
import { DevWalletError, ErrorCode } from '../errors.mjs';

export class SqliteWalletStore {
  /**
   * @param {string} dbPath Path to SQLite file or ':memory:'
   */
  constructor(dbPath = ':memory:') {
    this.dbPath = dbPath;
    this.db = new DatabaseSync(dbPath);
    this.db.exec('PRAGMA journal_mode = WAL; PRAGMA synchronous = FULL; PRAGMA busy_timeout = 5000;');
    this.db.exec(`
      CREATE TABLE IF NOT EXISTS dev_wallet_utxos (
        outpoint TEXT PRIMARY KEY NOT NULL,
        txid TEXT NOT NULL,
        vout INTEGER NOT NULL,
        satoshis INTEGER NOT NULL,
        locking_script_hex TEXT NOT NULL,
        beef_base64 TEXT NOT NULL,
        derivation_prefix TEXT,
        derivation_suffix TEXT,
        sender_identity_key TEXT,
        reserved_by_payout_id TEXT,
        spent_by_txid TEXT,
        created_at_ms INTEGER NOT NULL
      );
      CREATE INDEX IF NOT EXISTS idx_dev_wallet_utxos_spendable
        ON dev_wallet_utxos (spent_by_txid, reserved_by_payout_id, created_at_ms);

      CREATE TABLE IF NOT EXISTS dev_wallet_payouts (
        payout_id TEXT PRIMARY KEY NOT NULL,
        txid TEXT NOT NULL UNIQUE,
        recipient_identity_key TEXT NOT NULL,
        satoshis INTEGER NOT NULL,
        broadcast_status TEXT NOT NULL,
        relay_status TEXT NOT NULL,
        wallet_acceptance TEXT NOT NULL,
        record_json TEXT NOT NULL,
        created_at_ms INTEGER NOT NULL,
        updated_at_ms INTEGER NOT NULL
      );
      CREATE INDEX IF NOT EXISTS idx_dev_wallet_payouts_status
        ON dev_wallet_payouts (broadcast_status, relay_status, wallet_acceptance);

      CREATE TABLE IF NOT EXISTS dev_wallet_headers (
        height INTEGER PRIMARY KEY NOT NULL,
        hash TEXT NOT NULL,
        header_json TEXT NOT NULL
      );

      CREATE TABLE IF NOT EXISTS dev_wallet_rejected_txs (
        txid TEXT PRIMARY KEY NOT NULL,
        reason TEXT NOT NULL,
        created_at_ms INTEGER NOT NULL
      );
    `);
  }

  #rowToUtxo(r) {
    return {
      outpoint: r.outpoint,
      txid: r.txid,
      vout: r.vout,
      satoshis: r.satoshis,
      lockingScriptHex: r.locking_script_hex,
      beefBase64: r.beef_base64,
      derivationPrefix: r.derivation_prefix ?? null,
      derivationSuffix: r.derivation_suffix ?? null,
      senderIdentityKey: r.sender_identity_key ?? null,
      reservedByPayoutId: r.reserved_by_payout_id ?? null,
      spentByTxid: r.spent_by_txid ?? null,
      createdAtMs: r.created_at_ms,
    };
  }

  #tx(fn) {
    this.db.exec('BEGIN IMMEDIATE');
    try {
      const res = fn();
      this.db.exec('COMMIT');
      return res;
    } catch (err) {
      try { this.db.exec('ROLLBACK'); } catch { /* ignore */ }
      throw err;
    }
  }

  async upsertUtxo(utxo) {
    const txid = String(utxo.txid).toLowerCase();
    const vout = Number(utxo.vout);
    const outpoint = `${txid}.${vout}`;
    const now = Date.now();
    return this.#tx(() => {
      const existing = this.db.prepare('SELECT * FROM dev_wallet_utxos WHERE outpoint = ?').get(outpoint);
      if (existing && existing.spent_by_txid) {
        return this.#rowToUtxo(existing);
      }
      this.db.prepare(`
        INSERT INTO dev_wallet_utxos (
          outpoint, txid, vout, satoshis, locking_script_hex, beef_base64,
          derivation_prefix, derivation_suffix, sender_identity_key,
          reserved_by_payout_id, spent_by_txid, created_at_ms
        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, NULL, ?)
        ON CONFLICT(outpoint) DO UPDATE SET
          beef_base64 = excluded.beef_base64,
          derivation_prefix = COALESCE(excluded.derivation_prefix, dev_wallet_utxos.derivation_prefix),
          derivation_suffix = COALESCE(excluded.derivation_suffix, dev_wallet_utxos.derivation_suffix),
          sender_identity_key = COALESCE(excluded.sender_identity_key, dev_wallet_utxos.sender_identity_key)
        WHERE dev_wallet_utxos.spent_by_txid IS NULL
      `).run(
        outpoint,
        txid,
        vout,
        Number(utxo.satoshis),
        String(utxo.lockingScriptHex).toLowerCase(),
        String(utxo.beefBase64),
        utxo.derivationPrefix ?? null,
        utxo.derivationSuffix ?? null,
        utxo.senderIdentityKey ? String(utxo.senderIdentityKey).toLowerCase() : null,
        existing?.reserved_by_payout_id ?? null,
        existing?.created_at_ms ?? now,
      );
      const row = this.db.prepare('SELECT * FROM dev_wallet_utxos WHERE outpoint = ?').get(outpoint);
      return this.#rowToUtxo(row);
    });
  }

  async listSpendableUtxos() {
    const rows = this.db.prepare(
      'SELECT * FROM dev_wallet_utxos WHERE spent_by_txid IS NULL AND reserved_by_payout_id IS NULL ORDER BY created_at_ms ASC, satoshis ASC',
    ).all();
    return rows.map((r) => this.#rowToUtxo(r));
  }

  async reserveUtxos(payoutId, outpoints) {
    this.#tx(() => {
      const check = this.db.prepare('SELECT spent_by_txid, reserved_by_payout_id FROM dev_wallet_utxos WHERE outpoint = ?');
      const update = this.db.prepare('UPDATE dev_wallet_utxos SET reserved_by_payout_id = ? WHERE outpoint = ?');
      for (const op of outpoints) {
        const row = check.get(op);
        if (!row || row.spent_by_txid || (row.reserved_by_payout_id && row.reserved_by_payout_id !== payoutId)) {
          throw new DevWalletError(ErrorCode.INSUFFICIENT_FUNDS, `UTXO ${op} is no longer spendable`);
        }
      }
      for (const op of outpoints) {
        update.run(payoutId, op);
      }
    });
  }

  async releaseReservations(payoutId) {
    this.db.prepare('UPDATE dev_wallet_utxos SET reserved_by_payout_id = NULL WHERE reserved_by_payout_id = ? AND spent_by_txid IS NULL').run(payoutId);
  }

  async commitSignedPayout({ payout, spentOutpoints, changeUtxo }) {
    return this.#tx(() => {
      const existing = this.db.prepare('SELECT record_json FROM dev_wallet_payouts WHERE payout_id = ?').get(payout.payoutId);
      if (existing) {
        return JSON.parse(existing.record_json);
      }
      const check = this.db.prepare('SELECT spent_by_txid FROM dev_wallet_utxos WHERE outpoint = ?');
      const markSpent = this.db.prepare('UPDATE dev_wallet_utxos SET spent_by_txid = ?, reserved_by_payout_id = NULL WHERE outpoint = ?');
      for (const op of spentOutpoints) {
        const row = check.get(op);
        if (!row || (row.spent_by_txid && row.spent_by_txid !== payout.txid)) {
          throw new DevWalletError(ErrorCode.INSUFFICIENT_FUNDS, `UTXO ${op} already spent`);
        }
      }
      for (const op of spentOutpoints) {
        markSpent.run(payout.txid, op);
      }
      if (changeUtxo) {
        const ctxid = String(changeUtxo.txid).toLowerCase();
        const cvout = Number(changeUtxo.vout);
        const cop = `${ctxid}.${cvout}`;
        this.db.prepare(`
          INSERT OR IGNORE INTO dev_wallet_utxos (
            outpoint, txid, vout, satoshis, locking_script_hex, beef_base64,
            derivation_prefix, derivation_suffix, sender_identity_key,
            reserved_by_payout_id, spent_by_txid, created_at_ms
          ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, NULL, NULL, ?)
        `).run(
          cop,
          ctxid,
          cvout,
          Number(changeUtxo.satoshis),
          String(changeUtxo.lockingScriptHex).toLowerCase(),
          String(changeUtxo.beefBase64),
          changeUtxo.derivationPrefix ?? null,
          changeUtxo.derivationSuffix ?? null,
          changeUtxo.senderIdentityKey ? String(changeUtxo.senderIdentityKey).toLowerCase() : null,
          Date.now(),
        );
      }
      this.db.prepare(`
        INSERT INTO dev_wallet_payouts (
          payout_id, txid, recipient_identity_key, satoshis,
          broadcast_status, relay_status, wallet_acceptance,
          record_json, created_at_ms, updated_at_ms
        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
      `).run(
        payout.payoutId,
        payout.txid,
        payout.recipientIdentityKey,
        payout.satoshis,
        payout.broadcast?.status || 'unknown',
        payout.delivery?.relayStatus || 'pending',
        payout.delivery?.walletAcceptance || 'unknown',
        JSON.stringify(payout),
        payout.createdAtMs,
        payout.updatedAtMs,
      );
      return JSON.parse(JSON.stringify(payout));
    });
  }

  async getPayout(payoutId) {
    const row = this.db.prepare('SELECT record_json FROM dev_wallet_payouts WHERE payout_id = ?').get(String(payoutId));
    return row ? JSON.parse(row.record_json) : null;
  }

  async getPayoutByTxid(txid) {
    const row = this.db.prepare('SELECT record_json FROM dev_wallet_payouts WHERE txid = ?').get(String(txid).toLowerCase());
    return row ? JSON.parse(row.record_json) : null;
  }

  async updatePayout(payoutId, patch) {
    return this.#tx(() => {
      const row = this.db.prepare('SELECT record_json FROM dev_wallet_payouts WHERE payout_id = ?').get(String(payoutId));
      if (!row) return null;
      const cur = JSON.parse(row.record_json);
      const updated = { ...cur, ...patch, updatedAtMs: Date.now() };
      this.db.prepare(`
        UPDATE dev_wallet_payouts
        SET broadcast_status = ?, relay_status = ?, wallet_acceptance = ?, record_json = ?, updated_at_ms = ?
        WHERE payout_id = ?
      `).run(
        updated.broadcast?.status || 'unknown',
        updated.delivery?.relayStatus || 'pending',
        updated.delivery?.walletAcceptance || 'unknown',
        JSON.stringify(updated),
        updated.updatedAtMs,
        String(payoutId),
      );
      return updated;
    });
  }

  async listPayouts(filter = {}) {
    const clauses = [];
    const args = [];
    if (filter.broadcastStatus) {
      clauses.push('broadcast_status = ?');
      args.push(filter.broadcastStatus);
    }
    if (filter.relayStatus) {
      clauses.push('relay_status = ?');
      args.push(filter.relayStatus);
    }
    if (filter.walletAcceptance) {
      clauses.push('wallet_acceptance = ?');
      args.push(filter.walletAcceptance);
    }
    const where = clauses.length ? `WHERE ${clauses.join(' AND ')}` : '';
    const rows = this.db.prepare(`SELECT record_json FROM dev_wallet_payouts ${where} ORDER BY created_at_ms DESC`).all(...args);
    return rows.map((r) => JSON.parse(r.record_json));
  }

  async upsertHeader(header) {
    this.db.prepare(`
      INSERT INTO dev_wallet_headers (height, hash, header_json) VALUES (?, ?, ?)
      ON CONFLICT(height) DO UPDATE SET hash = excluded.hash, header_json = excluded.header_json
    `).run(Number(header.height), String(header.hash).toLowerCase(), JSON.stringify(header));
  }

  async listHeaders() {
    return this.db.prepare('SELECT header_json FROM dev_wallet_headers ORDER BY height ASC').all().map((r) => JSON.parse(r.header_json));
  }

  async getHeader(height) {
    const row = this.db.prepare('SELECT header_json FROM dev_wallet_headers WHERE height = ?').get(Number(height));
    return row ? JSON.parse(row.header_json) : null;
  }

  async markRejectedTx(txid, reason) {
    this.db.prepare(`
      INSERT INTO dev_wallet_rejected_txs (txid, reason, created_at_ms) VALUES (?, ?, ?)
      ON CONFLICT(txid) DO UPDATE SET reason = excluded.reason
    `).run(String(txid).toLowerCase(), String(reason || 'rejected'), Date.now());
  }

  async listRejectedTxids() {
    return this.db.prepare('SELECT txid FROM dev_wallet_rejected_txs').all().map((r) => r.txid);
  }

  async getBalance() {
    const row = this.db.prepare(`
      SELECT
        COALESCE(SUM(CASE WHEN reserved_by_payout_id IS NULL THEN satoshis ELSE 0 END), 0) AS spendable,
        COALESCE(SUM(CASE WHEN reserved_by_payout_id IS NOT NULL THEN satoshis ELSE 0 END), 0) AS reserved,
        COUNT(*) AS cnt
      FROM dev_wallet_utxos
      WHERE spent_by_txid IS NULL
    `).get();
    const spendableSatoshis = Number(row.spendable || 0);
    const reservedSatoshis = Number(row.reserved || 0);
    return {
      spendableSatoshis,
      reservedSatoshis,
      totalSatoshis: spendableSatoshis + reservedSatoshis,
      utxoCount: Number(row.cnt || 0),
    };
  }

  async close() {
    this.db.close();
  }
}
