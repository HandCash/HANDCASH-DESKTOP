// Copyright HandCash. Licensed under the Apache License, Version 2.0.
// Runtime-agnostic DevWallet core (zero node:fs, node:module, node:sqlite, or node:crypto imports).

import { DevWalletError, ErrorCode } from './errors.mjs';
import { randomBase64 } from './crypto/random.mjs';
import { estimateP2pkhFee, DEFAULT_SAT_PER_KB } from './crypto/beef.mjs';
import { MemoryWalletStore } from './stores/memory.mjs';
import { CompositeBroadcaster, defaultBroadcasters } from './broadcasters.mjs';
import { DEFAULT_HANDCASH_MESSAGEBOX_URL, MessageboxClient } from './messagebox.mjs';

function toBase64(input) {
  if (typeof input === 'string') return input.trim();
  if (input instanceof Uint8Array) return Buffer.from(input).toString('base64');
  throw new DevWalletError(ErrorCode.INVALID_PARAM, 'expected Uint8Array or base64 string');
}

function hydratePayout(record) {
  if (!record) return null;
  return {
    ...record,
    atomicBeef: Buffer.from(record.atomicBeefBase64, 'base64'),
  };
}

export class DevWalletBase {
  constructor(options = {}, resolveBackend = undefined) {
    if (!options.privateKey) {
      throw new DevWalletError(ErrorCode.INVALID_KEY, 'privateKey (or KeyProvider) is required');
    }
    this.#keyProvider = typeof options.privateKey === 'object' && typeof options.privateKey.getPrivateKey === 'function'
      ? options.privateKey
      : { getPrivateKey: () => options.privateKey };
    this.network = String(options.network || 'mainnet').toLowerCase().startsWith('test') ? 'testnet' : 'mainnet';
    const requestedBackend = options.cryptoBackend || 'auto';
    if (requestedBackend && typeof requestedBackend === 'object' && typeof requestedBackend.deriveIdentity === 'function') {
      this.backend = requestedBackend;
    } else if (typeof resolveBackend === 'function') {
      this.backend = resolveBackend(requestedBackend);
    } else {
      throw new DevWalletError(ErrorCode.WASM_UNAVAILABLE, 'no crypto backend loader provided');
    }
    this.store = options.store || new MemoryWalletStore();
    this.allowUnverifiedTestHeaders = Boolean(options.allowUnverifiedTestHeaders);
    const providers = Array.isArray(options.broadcasters)
      ? options.broadcasters
      : defaultBroadcasters({ testnet: this.network === 'testnet', fetch: options.fetch });
    this.broadcaster = new CompositeBroadcaster(providers, { strategy: options.broadcastStrategy || 'untilSuccess' });
    this.messagebox = new MessageboxClient({
      backend: this.backend,
      defaultBaseUrl: options.messageboxUrl || DEFAULT_HANDCASH_MESSAGEBOX_URL,
      lookupUrl: options.messageboxLookupUrl,
      enableLookup: Boolean(options.enableMessageboxLookup),
      fetch: options.fetch,
    });
    this.#identity = this.backend.deriveIdentity(this.#privateKey(), this.network);
    this.#initialHeaders = Array.isArray(options.headers) ? options.headers : [];
  }

  #keyProvider;
  #identity;
  #initialHeaders;
  #inFlightPayouts = new Map();

  #privateKey() {
    return this.#keyProvider.getPrivateKey();
  }

  getIdentity() {
    return {
      ...this.#identity,
      network: this.network,
      cryptoBackend: this.backend.kind,
    };
  }

  async getBalance() {
    return this.store.getBalance();
  }

  async syncHeaders(headers) {
    let added = 0;
    for (const h of headers || []) {
      if (!this.allowUnverifiedTestHeaders && typeof this.backend.verifyHeaderPow === 'function') {
        this.backend.verifyHeaderPow(h);
      }
      await this.store.upsertHeader(h);
      added++;
    }
    return { added };
  }

  async #allHeaders() {
    const stored = await this.store.listHeaders();
    if (!this.#initialHeaders.length) return stored;
    const byHeight = new Map();
    for (const h of this.#initialHeaders) byHeight.set(h.height, h);
    for (const h of stored) byHeight.set(h.height, h);
    return [...byHeight.values()];
  }

  async verifyBeefSpv(beefOrBase64, options = {}) {
    const headers = [...(await this.#allHeaders()), ...(options.headers || [])];
    const rejectedTxids = options.ignoreRejectedCache ? [] : await this.store.listRejectedTxids();
    return this.backend.verifyBeefSpv({
      beefBase64: toBase64(beefOrBase64),
      subjectTxid: options.subjectTxid,
      network: options.network || this.network,
      headers,
      rejectedTxids,
      allowUnverifiedTestHeaders: options.allowUnverifiedTestHeaders ?? this.allowUnverifiedTestHeaders,
    });
  }

  async verifyIncomingPayment(options) {
    const headers = [...(await this.#allHeaders()), ...(options.headers || [])];
    const rejectedTxids = await this.store.listRejectedTxids();
    const hasBrc29 = Boolean(options.senderIdentityKey && options.derivationPrefix && options.derivationSuffix);
    const expectedScript = options.expectedLockingScriptHex
      || (!hasBrc29 ? this.#identity.lockingScriptHex : undefined);
    return this.backend.verifyIncomingPayment({
      beefBase64: toBase64(options.atomicBeef ?? options.beefBase64),
      subjectTxid: options.subjectTxid,
      network: options.network || this.network,
      headers,
      rejectedTxids,
      allowUnverifiedTestHeaders: options.allowUnverifiedTestHeaders ?? this.allowUnverifiedTestHeaders,
      expectedLockingScriptHex: expectedScript,
      recipientPrivateKey: hasBrc29 ? this.#privateKey() : undefined,
      senderIdentityKey: options.senderIdentityKey,
      derivationPrefix: options.derivationPrefix,
      derivationSuffix: options.derivationSuffix,
      expectedOutputIndex: options.expectedOutputIndex,
      minSatoshis: options.minSatoshis ?? 1,
    });
  }

  async internalizePayment(options) {
    const verified = await this.verifyIncomingPayment(options);
    const utxo = await this.store.upsertUtxo({
      txid: verified.txid,
      vout: verified.vout,
      satoshis: verified.satoshis,
      lockingScriptHex: verified.lockingScriptHex,
      beefBase64: verified.atomicBeefBase64,
      derivationPrefix: options.derivationPrefix ?? null,
      derivationSuffix: options.derivationSuffix ?? null,
      senderIdentityKey: options.senderIdentityKey ?? null,
    });
    return { verified: verified.verified, utxo };
  }

  async importFundingUtxo(options) {
    return this.internalizePayment({
      atomicBeef: options.atomicBeef ?? options.beefBase64,
      expectedOutputIndex: options.vout,
      derivationPrefix: options.derivationPrefix,
      derivationSuffix: options.derivationSuffix,
      senderIdentityKey: options.senderIdentityKey,
      expectedLockingScriptHex: options.expectedLockingScriptHex || this.#identity.lockingScriptHex,
      minSatoshis: options.minSatoshis ?? 1,
      headers: options.headers,
    });
  }

  async createPayout(options) {
    const payoutId = String(options?.payoutId || '').trim();
    if (!payoutId) {
      throw new DevWalletError(ErrorCode.INVALID_PARAM, 'caller-supplied payoutId is required for idempotency');
    }
    // Serialize concurrent calls for the exact same payoutId in this process.
    const pending = this.#inFlightPayouts.get(payoutId);
    if (pending) return pending;
    const task = this.#createPayoutInner({ ...options, payoutId });
    this.#inFlightPayouts.set(payoutId, task);
    try {
      return await task;
    } finally {
      this.#inFlightPayouts.delete(payoutId);
    }
  }

  async #createPayoutInner(options) {
    const {
      payoutId,
      recipientIdentityKey,
      satoshis,
      note = undefined,
      feeRateSatPerKb = DEFAULT_SAT_PER_KB,
      broadcast = true,
      deliver = true,
      messageboxUrl = undefined,
      encrypt = true,
    } = options;
    const normRecipient = String(recipientIdentityKey || '').trim().toLowerCase();
    if (!/^(02|03)[0-9a-f]{64}$/.test(normRecipient)) {
      throw new DevWalletError(ErrorCode.INVALID_PARAM, 'recipientIdentityKey must be a 66-char compressed pubkey hex');
    }
    if (!Number.isInteger(satoshis) || satoshis <= 0) {
      throw new DevWalletError(ErrorCode.INVALID_PARAM, 'satoshis must be a positive integer');
    }

    let record = await this.store.getPayout(payoutId);
    if (record) {
      if (record.recipientIdentityKey !== normRecipient || record.satoshis !== satoshis) {
        throw new DevWalletError(
          ErrorCode.IDEMPOTENCY_CONFLICT,
          `payoutId ${payoutId} already exists with different recipient or satoshis`,
          { existingTxid: record.txid, existingRecipient: record.recipientIdentityKey, existingSatoshis: record.satoshis },
        );
      }
      return hydratePayout(await this.#drivePayoutLifecycle(record, { broadcast, deliver, messageboxUrl, encrypt }));
    }

    // Select spendable UTXOs and reserve atomically before signing.
    const spendable = await this.store.listSpendableUtxos();
    const selected = [];
    let totalIn = 0;
    for (const u of spendable) {
      selected.push(u);
      totalIn += u.satoshis;
      const estFee = estimateP2pkhFee(selected.length, [{ lockingScript: Buffer.alloc(25) }, { lockingScript: Buffer.alloc(25) }], feeRateSatPerKb);
      if (totalIn >= satoshis + estFee) break;
    }
    const minFee = estimateP2pkhFee(Math.max(1, selected.length), [{ lockingScript: Buffer.alloc(25) }], feeRateSatPerKb);
    if (!selected.length || totalIn < satoshis + minFee) {
      throw new DevWalletError(
        ErrorCode.INSUFFICIENT_FUNDS,
        `insufficient spendable funds: have ${totalIn} sats, need at least ${satoshis + minFee} sats`,
      );
    }
    const selectedOutpoints = selected.map((u) => u.outpoint);
    await this.store.reserveUtxos(payoutId, selectedOutpoints);

    let built;
    try {
      const derivationPrefix = options.derivationPrefix || randomBase64(16);
      const derivationSuffix = options.derivationSuffix || randomBase64(16);
      const changePrefix = randomBase64(16);
      const changeSuffix = randomBase64(16);
      const headers = await this.#allHeaders();
      built = this.backend.buildBrc29Payout({
        senderPrivateKey: this.#privateKey(),
        recipientIdentityKey: normRecipient,
        satoshis,
        derivationPrefix,
        derivationSuffix,
        changeDerivationPrefix: changePrefix,
        changeDerivationSuffix: changeSuffix,
        feeRateSatPerKb,
        network: this.network,
        headers,
        allowUnverifiedTestHeaders: this.allowUnverifiedTestHeaders,
        inputs: selected.map((u) => ({
          txid: u.txid,
          vout: u.vout,
          satoshis: u.satoshis,
          lockingScriptHex: u.lockingScriptHex,
          beefBase64: u.beefBase64,
          derivationPrefix: u.derivationPrefix,
          derivationSuffix: u.derivationSuffix,
          senderIdentityKey: u.senderIdentityKey,
        })),
      });
    } catch (err) {
      await this.store.releaseReservations(payoutId);
      throw err;
    }

    const now = Date.now();
    const initialRecord = {
      payoutId,
      txid: built.txid,
      outputIndex: built.outputIndex,
      recipientIdentityKey: normRecipient,
      satoshis: built.satoshis,
      feeSatoshis: built.feeSatoshis,
      note: note ?? null,
      atomicBeefBase64: built.atomicBeefBase64,
      atomicBeefBytes: built.atomicBeefBytes,
      efHex: built.efHex,
      rawTxHex: built.rawTxHex,
      remittance: {
        ...built.remittance,
        ...(note ? { note } : {}),
      },
      broadcast: { status: 'unknown', attempts: 0 },
      delivery: {
        relayStatus: deliver ? 'pending' : 'skipped',
        walletAcceptance: 'unknown',
        attempts: 0,
      },
      createdAtMs: now,
      updatedAtMs: now,
    };

    const changeUtxo = built.changeOutput
      ? {
          txid: built.txid,
          vout: built.changeOutput.vout,
          satoshis: built.changeOutput.satoshis,
          lockingScriptHex: built.changeOutput.lockingScriptHex,
          beefBase64: built.atomicBeefBase64,
          derivationPrefix: built.changeOutput.derivationPrefix,
          derivationSuffix: built.changeOutput.derivationSuffix,
          senderIdentityKey: this.#identity.identityKey,
        }
      : null;

    // Atomic commit of signed tx + spent inputs + change UTXO before any network I/O.
    record = await this.store.commitSignedPayout({
      payout: initialRecord,
      spentOutpoints: selectedOutpoints,
      changeUtxo,
    });

    return hydratePayout(await this.#drivePayoutLifecycle(record, { broadcast, deliver, messageboxUrl, encrypt }));
  }

  async #drivePayoutLifecycle(record, { broadcast, deliver, messageboxUrl, encrypt }) {
    let current = record;
    if (broadcast && current.broadcast?.status === 'unknown') {
      const verdict = await this.broadcaster.broadcast({
        txid: current.txid,
        atomicBeef: Buffer.from(current.atomicBeefBase64, 'base64'),
        efHex: current.efHex,
        rawTxHex: current.rawTxHex,
      });
      const nextBroadcast = {
        ...verdict,
        attempts: (current.broadcast?.attempts || 0) + 1,
        lastAttemptAtMs: Date.now(),
      };
      if (verdict.status === 'rejected' && verdict.permanent) {
        await this.store.markRejectedTx(current.txid, verdict.reason || 'rejected');
      }
      current = await this.store.updatePayout(current.payoutId, { broadcast: nextBroadcast });
    }

    const shouldDeliver = deliver
      && current.broadcast?.status !== 'rejected'
      && current.delivery?.relayStatus !== 'queued';
    if (shouldDeliver) {
      let del;
      try {
        del = await this.messagebox.deliverPeerPayNotice({
          privateKey: this.#privateKey(),
          recipientIdentityKey: current.recipientIdentityKey,
          txid: current.txid,
          outputIndex: current.outputIndex,
          satoshis: current.satoshis,
          derivationPrefix: current.remittance.derivationPrefix,
          derivationSuffix: current.remittance.derivationSuffix,
          atomicBeefBase64: current.atomicBeefBase64,
          note: current.note ?? undefined,
          messageboxUrl,
          encrypt,
        });
      } catch (err) {
        del = {
          relayStatus: 'failed',
          error: err?.message || 'delivery failed',
          code: err?.code,
        };
      }
      const nextDelivery = {
        ...current.delivery,
        ...del,
        attempts: (current.delivery?.attempts || 0) + 1,
        lastAttemptAtMs: Date.now(),
      };
      current = await this.store.updatePayout(current.payoutId, { delivery: nextDelivery });
    }
    return current;
  }

  async getPayoutStatus(payoutId) {
    return hydratePayout(await this.store.getPayout(payoutId));
  }

  async listPayouts(filter = {}) {
    const rows = await this.store.listPayouts(filter);
    return rows.map(hydratePayout);
  }

  async pollReceipts({ messageboxUrl = undefined } = {}) {
    const receipts = await this.messagebox.pollPaymentReceipts({
      privateKey: this.#privateKey(),
      baseUrl: messageboxUrl,
    });
    const updated = [];
    for (const item of receipts) {
      const payout = await this.store.getPayoutByTxid(item.receipt.txid);
      if (!payout) continue;
      if (payout.recipientIdentityKey !== item.receipt.recipientIdentityKey) continue;
      const nextDelivery = {
        ...payout.delivery,
        walletAcceptance: item.receipt.status,
        walletAcceptedAtMs: item.receipt.acceptedAt,
        ...(item.receipt.reason ? { walletRejectionReason: item.receipt.reason } : {}),
      };
      const saved = await this.store.updatePayout(payout.payoutId, { delivery: nextDelivery });
      if (saved) updated.push(hydratePayout(saved));
    }
    return { receiptsCount: receipts.length, updatedPayouts: updated };
  }

  async retryPending({ messageboxUrl = undefined, encrypt = true } = {}) {
    const all = await this.store.listPayouts();
    let retriedBroadcast = 0;
    let retriedDelivery = 0;
    for (const p of all) {
      let cur = p;
      if (cur.broadcast?.status === 'unknown') {
        const queried = await this.broadcaster.queryStatus(cur.txid);
        if (queried && queried.status !== 'unknown') {
          if (queried.status === 'rejected' && queried.permanent) {
            await this.store.markRejectedTx(cur.txid, queried.reason || 'rejected');
          }
          cur = await this.store.updatePayout(cur.payoutId, {
            broadcast: { ...cur.broadcast, ...queried, lastAttemptAtMs: Date.now() },
          });
        } else {
          cur = await this.#drivePayoutLifecycle(cur, { broadcast: true, deliver: false, messageboxUrl, encrypt });
          retriedBroadcast++;
        }
      }
      if (cur.broadcast?.status !== 'rejected' && (cur.delivery?.relayStatus === 'pending' || cur.delivery?.relayStatus === 'retryable')) {
        await this.#drivePayoutLifecycle(cur, { broadcast: false, deliver: true, messageboxUrl, encrypt });
        retriedDelivery++;
      }
    }
    const receipts = await this.pollReceipts({ messageboxUrl });
    return { retriedBroadcast, retriedDelivery, receiptsUpdated: receipts.updatedPayouts.length };
  }

  async close() {
    await this.store.close();
  }
}
