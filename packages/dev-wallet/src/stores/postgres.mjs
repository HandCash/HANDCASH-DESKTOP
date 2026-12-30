// Copyright HandCash. Licensed under the Apache License, Version 2.0.
// PostgreSQL WalletStore adapter working with any `pg`-compatible Pool (query + connect)
// using row-level `FOR UPDATE` locks for safe multi-instance Node 22 deployments.

import { DevWalletError, ErrorCode } from '../errors.mjs';

export const POSTGRES_SCHEMA_SQL = `
CREATE TABLE IF NOT EXISTS dev_wallet_utxos (
  outpoint TEXT PRIMARY KEY,
  txid TEXT NOT NULL,
  vout INTEGER NOT NULL,
  satoshis BIGINT NOT NULL,
  locking_script_hex TEXT NOT NULL,
  beef_base64 TEXT NOT NULL,
  derivation_prefix TEXT,
  derivation_suffix TEXT,
  sender_identity_key TEXT,
  reserved_by_payout_id TEXT,
  spent_by_txid TEXT,
  created_at_ms BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_dev_wallet_utxos_spendable
  ON dev_wallet_utxos (created_at_ms, satoshis)
  WHERE spent_by_txid IS NULL AND reserved_by_payout_id IS NULL;

CREATE TABLE IF NOT EXISTS dev_wallet_payouts (
  payout_id TEXT PRIMARY KEY,
  txid TEXT NOT NULL UNIQUE,
  recipient_identity_key TEXT NOT NULL,
  satoshis BIGINT NOT NULL,
  broadcast_status TEXT NOT NULL,
  relay_status TEXT NOT NULL,
  wallet_acceptance TEXT NOT NULL,
  record_json JSONB NOT NULL,
  created_at_ms BIGINT NOT NULL,
  updated_at_ms BIGINT NOT NULL
);

CREATE TABLE IF NOT EXISTS dev_wallet_headers (
  height BIGINT PRIMARY KEY,
  hash TEXT NOT NULL,
  header_json JSONB NOT NULL
);

CREATE TABLE IF NOT EXISTS dev_wallet_rejected_txs (
  txid TEXT PRIMARY KEY,
  reason TEXT NOT NULL,
  created_at_ms BIGINT NOT NULL
);
`;

function rowToUtxo(r) {
  return {
    outpoint: r.outpoint,
    txid: r.txid,
    vout: Number(r.vout),
    satoshis: Number(r.satoshis),
    lockingScriptHex: r.locking_script_hex,
    beefBase64: r.beef_base64,
    derivationPrefix: r.derivation_prefix ?? null,
    derivationSuffix: r.derivation_suffix ?? null,
    senderIdentityKey: r.sender_identity_key ?? null,
    reservedByPayoutId: r.reserved_by_payout_id ?? null,
    spentByTxid: r.spent_by_txid ?? null,
    createdAtMs: Number(r.created_at_ms),
  };
}

export class PostgresWalletStore {
  /**
   * @param {{ query: (sql: string, params?: any[]) => Promise<{ rows: any[] }>, connect: () => Promise<{ query: (sql: string, params?: any[]) => Promise<{ rows: any[] }>, release: () => void }> }} pool
   */
  constructor(pool) {
    if (!pool || typeof pool.query !== 'function' || typeof pool.connect !== 'function') {
      throw new DevWalletError(ErrorCode.INVALID_PARAM, 'PostgresWalletStore requires a pg-compatible pool');
    }
    this.pool = pool;
  }

  async migrate() {
    await this.pool.query(POSTGRES_SCHEMA_SQL);
  }

  async #withTx(fn) {
    const client = await this.pool.connect();
    try {
      await client.query('BEGIN');
      const res = await fn(client);
      await client.query('COMMIT');
      return res;
    } catch (err) {
      try { await client.query('ROLLBACK'); } catch { /* ignore */ }
      throw err;
    } finally {
      client.release();
    }
  }

  async upsertUtxo(utxo) {
    const txid = String(utxo.txid).toLowerCase();
    const vout = Number(utxo.vout);
    const outpoint = `${txid}.${vout}`;
    const { rows } = await this.pool.query(`
      INSERT INTO dev_wallet_utxos (
        outpoint, txid, vout, satoshis, locking_script_hex, beef_base64,
        derivation_prefix, derivation_suffix, sender_identity_key, created_at_ms
      ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)
      ON CONFLICT(outpoint) DO UPDATE SET
        beef_base64 = EXCLUDED.beef_base64
      WHERE dev_wallet_utxos.spent_by_txid IS NULL
      RETURNING *
    `, [
      outpoint, txid, vout, Number(utxo.satoshis), String(utxo.lockingScriptHex).toLowerCase(),
      String(utxo.beefBase64), utxo.derivationPrefix ?? null, utxo.derivationSuffix ?? null,
      utxo.senderIdentityKey ? String(utxo.senderIdentityKey).toLowerCase() : null, Date.now(),
    ]);
    if (rows[0]) return rowToUtxo(rows[0]);
    const cur = await this.pool.query('SELECT * FROM dev_wallet_utxos WHERE outpoint = $1', [outpoint]);
    return cur.rows[0] ? rowToUtxo(cur.rows[0]) : null;
  }

  async listSpendableUtxos() {
    const { rows } = await this.pool.query(
      'SELECT * FROM dev_wallet_utxos WHERE spent_by_txid IS NULL AND reserved_by_payout_id IS NULL ORDER BY created_at_ms ASC, satoshis ASC',
    );
    return rows.map(rowToUtxo);
  }

  async reserveUtxos(payoutId, outpoints) {
    await this.#withTx(async (client) => {
      const { rows } = await client.query(
        'SELECT outpoint, spent_by_txid, reserved_by_payout_id FROM dev_wallet_utxos WHERE outpoint = ANY($1) FOR UPDATE',
        [outpoints],
      );
      if (rows.length !== outpoints.length) {
        throw new DevWalletError(ErrorCode.INSUFFICIENT_FUNDS, 'one or more UTXOs not found');
      }
      for (const r of rows) {
        if (r.spent_by_txid || (r.reserved_by_payout_id && r.reserved_by_payout_id !== payoutId)) {
          throw new DevWalletError(ErrorCode.INSUFFICIENT_FUNDS, `UTXO ${r.outpoint} is no longer spendable`);
        }
      }
      await client.query(
        'UPDATE dev_wallet_utxos SET reserved_by_payout_id = $1 WHERE outpoint = ANY($2)',
        [payoutId, outpoints],
      );
    });
  }

  async releaseReservations(payoutId) {
    await this.pool.query(
      'UPDATE dev_wallet_utxos SET reserved_by_payout_id = NULL WHERE reserved_by_payout_id = $1 AND spent_by_txid IS NULL',
      [payoutId],
    );
  }

  async commitSignedPayout({ payout, spentOutpoints, changeUtxo }) {
    return this.#withTx(async (client) => {
      const existing = await client.query('SELECT record_json FROM dev_wallet_payouts WHERE payout_id = $1 FOR UPDATE', [payout.payoutId]);
      if (existing.rows[0]) return existing.rows[0].record_json;
      const locked = await client.query('SELECT outpoint, spent_by_txid FROM dev_wallet_utxos WHERE outpoint = ANY($1) FOR UPDATE', [spentOutpoints]);
      if (locked.rows.length !== spentOutpoints.length) {
        throw new DevWalletError(ErrorCode.INSUFFICIENT_FUNDS, 'one or more UTXOs missing on commit');
      }
      for (const r of locked.rows) {
        if (r.spent_by_txid && r.spent_by_txid !== payout.txid) {
          throw new DevWalletError(ErrorCode.INSUFFICIENT_FUNDS, `UTXO ${r.outpoint} already spent`);
        }
      }
      await client.query(
        'UPDATE dev_wallet_utxos SET spent_by_txid = $1, reserved_by_payout_id = NULL WHERE outpoint = ANY($2)',
        [payout.txid, spentOutpoints],
      );
      if (changeUtxo) {
        const ctxid = String(changeUtxo.txid).toLowerCase();
        const cvout = Number(changeUtxo.vout);
        await client.query(`
          INSERT INTO dev_wallet_utxos (
            outpoint, txid, vout, satoshis, locking_script_hex, beef_base64,
            derivation_prefix, derivation_suffix, sender_identity_key, created_at_ms
          ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10) ON CONFLICT (outpoint) DO NOTHING
        `, [
          `${ctxid}.${cvout}`, ctxid, cvout, Number(changeUtxo.satoshis),
          String(changeUtxo.lockingScriptHex).toLowerCase(), String(changeUtxo.beefBase64),
          changeUtxo.derivationPrefix ?? null, changeUtxo.derivationSuffix ?? null,
          changeUtxo.senderIdentityKey ? String(changeUtxo.senderIdentityKey).toLowerCase() : null,
          Date.now(),
        ]);
      }
      await client.query(`
        INSERT INTO dev_wallet_payouts (
          payout_id, txid, recipient_identity_key, satoshis,
          broadcast_status, relay_status, wallet_acceptance,
          record_json, created_at_ms, updated_at_ms
        ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8::jsonb,$9,$10)
      `, [
        payout.payoutId, payout.txid, payout.recipientIdentityKey, payout.satoshis,
        payout.broadcast?.status || 'unknown', payout.delivery?.relayStatus || 'pending',
        payout.delivery?.walletAcceptance || 'unknown', JSON.stringify(payout),
        payout.createdAtMs, payout.updatedAtMs,
      ]);
      return payout;
    });
  }

  async getPayout(payoutId) {
    const { rows } = await this.pool.query('SELECT record_json FROM dev_wallet_payouts WHERE payout_id = $1', [String(payoutId)]);
    return rows[0]?.record_json ?? null;
  }

  async getPayoutByTxid(txid) {
    const { rows } = await this.pool.query('SELECT record_json FROM dev_wallet_payouts WHERE txid = $1', [String(txid).toLowerCase()]);
    return rows[0]?.record_json ?? null;
  }

  async updatePayout(payoutId, patch) {
    return this.#withTx(async (client) => {
      const { rows } = await client.query('SELECT record_json FROM dev_wallet_payouts WHERE payout_id = $1 FOR UPDATE', [String(payoutId)]);
      if (!rows[0]) return null;
      const updated = { ...rows[0].record_json, ...patch, updatedAtMs: Date.now() };
      await client.query(`
        UPDATE dev_wallet_payouts
        SET broadcast_status = $1, relay_status = $2, wallet_acceptance = $3, record_json = $4::jsonb, updated_at_ms = $5
        WHERE payout_id = $6
      `, [
        updated.broadcast?.status || 'unknown',
        updated.delivery?.relayStatus || 'pending',
        updated.delivery?.walletAcceptance || 'unknown',
        JSON.stringify(updated),
        updated.updatedAtMs,
        String(payoutId),
      ]);
      return updated;
    });
  }

  async listPayouts(filter = {}) {
    const clauses = [];
    const params = [];
    if (filter.broadcastStatus) { params.push(filter.broadcastStatus); clauses.push(`broadcast_status = $${params.length}`); }
    if (filter.relayStatus) { params.push(filter.relayStatus); clauses.push(`relay_status = $${params.length}`); }
    if (filter.walletAcceptance) { params.push(filter.walletAcceptance); clauses.push(`wallet_acceptance = $${params.length}`); }
    const where = clauses.length ? `WHERE ${clauses.join(' AND ')}` : '';
    const { rows } = await this.pool.query(`SELECT record_json FROM dev_wallet_payouts ${where} ORDER BY created_at_ms DESC`, params);
    return rows.map((r) => r.record_json);
  }

  async upsertHeader(header) {
    await this.pool.query(`
      INSERT INTO dev_wallet_headers (height, hash, header_json) VALUES ($1,$2,$3::jsonb)
      ON CONFLICT(height) DO UPDATE SET hash = EXCLUDED.hash, header_json = EXCLUDED.header_json
    `, [Number(header.height), String(header.hash).toLowerCase(), JSON.stringify(header)]);
  }

  async listHeaders() {
    const { rows } = await this.pool.query('SELECT header_json FROM dev_wallet_headers ORDER BY height ASC');
    return rows.map((r) => r.header_json);
  }

  async getHeader(height) {
    const { rows } = await this.pool.query('SELECT header_json FROM dev_wallet_headers WHERE height = $1', [Number(height)]);
    return rows[0]?.header_json ?? null;
  }

  async markRejectedTx(txid, reason) {
    await this.pool.query(`
      INSERT INTO dev_wallet_rejected_txs (txid, reason, created_at_ms) VALUES ($1,$2,$3)
      ON CONFLICT(txid) DO UPDATE SET reason = EXCLUDED.reason
    `, [String(txid).toLowerCase(), String(reason || 'rejected'), Date.now()]);
  }

  async listRejectedTxids() {
    const { rows } = await this.pool.query('SELECT txid FROM dev_wallet_rejected_txs');
    return rows.map((r) => r.txid);
  }

  async getBalance() {
    const { rows } = await this.pool.query(`
      SELECT
        COALESCE(SUM(CASE WHEN reserved_by_payout_id IS NULL THEN satoshis ELSE 0 END), 0) AS spendable,
        COALESCE(SUM(CASE WHEN reserved_by_payout_id IS NOT NULL THEN satoshis ELSE 0 END), 0) AS reserved,
        COUNT(*) AS cnt
      FROM dev_wallet_utxos WHERE spent_by_txid IS NULL
    `);
    const spendableSatoshis = Number(rows[0]?.spendable || 0);
    const reservedSatoshis = Number(rows[0]?.reserved || 0);
    return {
      spendableSatoshis,
      reservedSatoshis,
      totalSatoshis: spendableSatoshis + reservedSatoshis,
      utxoCount: Number(rows[0]?.cnt || 0),
    };
  }

  async close() {}
}
