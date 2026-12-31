// Copyright HandCash. Licensed under the Apache License, Version 2.0.

export type Network = 'mainnet' | 'testnet';
export type BroadcastStatus = 'accepted' | 'rejected' | 'unknown';
export type RelayStatus = 'pending' | 'queued' | 'retryable' | 'failed' | 'skipped';
export type WalletAcceptanceStatus = 'unknown' | 'accepted' | 'rejected';

export const ErrorCode: {
  readonly BEEF_PARSE_ERROR: 'BEEF_PARSE_ERROR';
  readonly SUBJECT_MISMATCH: 'SUBJECT_MISMATCH';
  readonly INCOMPLETE_ANCESTRY: 'INCOMPLETE_ANCESTRY';
  readonly MISSING_VERIFIED_HEADER: 'MISSING_VERIFIED_HEADER';
  readonly INVALID_BUMP_MERKLE_PROOF: 'INVALID_BUMP_MERKLE_PROOF';
  readonly INVALID_HEADER_POW: 'INVALID_HEADER_POW';
  readonly TX_NOT_FINAL: 'TX_NOT_FINAL';
  readonly INVALID_VALUE_CONSERVATION: 'INVALID_VALUE_CONSERVATION';
  readonly INVALID_SIGNATURE: 'INVALID_SIGNATURE';
  readonly DUPLICATE_INPUT: 'DUPLICATE_INPUT';
  readonly OUT_OF_RANGE_VOUT: 'OUT_OF_RANGE_VOUT';
  readonly OUTPUT_MISMATCH: 'OUTPUT_MISMATCH';
  readonly REJECTED_ANCESTOR: 'REJECTED_ANCESTOR';
  readonly SPV_VERIFICATION_FAILED: 'SPV_VERIFICATION_FAILED';
  readonly INSUFFICIENT_FUNDS: 'INSUFFICIENT_FUNDS';
  readonly IDEMPOTENCY_CONFLICT: 'IDEMPOTENCY_CONFLICT';
  readonly PAYLOAD_TOO_LARGE: 'PAYLOAD_TOO_LARGE';
  readonly INVALID_KEY: 'INVALID_KEY';
  readonly INVALID_PARAM: 'INVALID_PARAM';
  readonly AUTH_FAILED: 'AUTH_FAILED';
  readonly CRYPTO_ERROR: 'CRYPTO_ERROR';
  readonly WASM_UNAVAILABLE: 'WASM_UNAVAILABLE';
};

export type ErrorCodeValue = (typeof ErrorCode)[keyof typeof ErrorCode];

export class DevWalletError extends Error {
  readonly code: ErrorCodeValue;
  readonly details?: Record<string, unknown>;
  constructor(code: ErrorCodeValue, message: string, details?: Record<string, unknown>);
}

export interface BlockHeader {
  height: number;
  hash: string;
  version: number;
  previousHash: string;
  merkleRoot: string;
  time: number;
  bits: number;
  nonce: number;
}

export interface VerifiedBeef {
  subjectTxid: string;
  minedBlockHeight: number | null;
  minedMerkleRoot: string | null;
  verifiedTxCount: number;
  verifiedBumpCount: number;
}

export interface Brc29Remittance {
  protocol: 'brc29';
  senderIdentityKey: string;
  recipientIdentityKey: string;
  derivationPrefix: string;
  derivationSuffix: string;
  outputIndex: number;
  satoshis: number;
  brc29Uri: string;
  note?: string;
}

export interface BroadcastVerdict {
  status: BroadcastStatus;
  provider?: string;
  statusCode?: number;
  reason?: string;
  permanent?: boolean;
  conflictTxid?: string | null;
  conflictOutpoints?: string[];
  txStatus?: string;
  attempts?: number | BroadcastVerdict[];
  lastAttemptAtMs?: number;
}

export interface DeliveryState {
  relayStatus: RelayStatus;
  walletAcceptance: WalletAcceptanceStatus;
  host?: string;
  messageId?: string;
  serverMessageId?: string;
  statusCode?: number;
  error?: string;
  attempts: number;
  deliveredAtMs?: number;
  lastAttemptAtMs?: number;
  walletAcceptedAtMs?: number;
  walletRejectionReason?: string;
}

export interface PayoutRecord {
  payoutId: string;
  txid: string;
  outputIndex: number;
  recipientIdentityKey: string;
  satoshis: number;
  feeSatoshis: number;
  note: string | null;
  atomicBeef: Uint8Array;
  atomicBeefBase64: string;
  atomicBeefBytes: number;
  efHex: string;
  rawTxHex: string;
  remittance: Brc29Remittance;
  broadcast: BroadcastVerdict;
  delivery: DeliveryState;
  createdAtMs: number;
  updatedAtMs: number;
}

export interface UtxoRecord {
  outpoint: string;
  txid: string;
  vout: number;
  satoshis: number;
  lockingScriptHex: string;
  beefBase64: string;
  derivationPrefix: string | null;
  derivationSuffix: string | null;
  senderIdentityKey: string | null;
  reservedByPayoutId: string | null;
  spentByTxid: string | null;
  createdAtMs: number;
}

export interface BalanceSummary {
  spendableSatoshis: number;
  reservedSatoshis: number;
  totalSatoshis: number;
  utxoCount: number;
}

export interface WalletStore {
  upsertUtxo(utxo: Partial<UtxoRecord> & { txid: string; vout: number; satoshis: number; lockingScriptHex: string; beefBase64: string }): Promise<UtxoRecord>;
  listSpendableUtxos(): Promise<UtxoRecord[]>;
  reserveUtxos(payoutId: string, outpoints: string[]): Promise<void>;
  releaseReservations(payoutId: string): Promise<void>;
  commitSignedPayout(args: { payout: Omit<PayoutRecord, 'atomicBeef'>; spentOutpoints: string[]; changeUtxo: any }): Promise<Omit<PayoutRecord, 'atomicBeef'>>;
  getPayout(payoutId: string): Promise<Omit<PayoutRecord, 'atomicBeef'> | null>;
  getPayoutByTxid(txid: string): Promise<Omit<PayoutRecord, 'atomicBeef'> | null>;
  updatePayout(payoutId: string, patch: Partial<Omit<PayoutRecord, 'atomicBeef'>>): Promise<Omit<PayoutRecord, 'atomicBeef'> | null>;
  listPayouts(filter?: { broadcastStatus?: BroadcastStatus; relayStatus?: RelayStatus; walletAcceptance?: WalletAcceptanceStatus }): Promise<Omit<PayoutRecord, 'atomicBeef'>[]>;
  upsertHeader(header: BlockHeader): Promise<void>;
  listHeaders(): Promise<BlockHeader[]>;
  getHeader(height: number): Promise<BlockHeader | null>;
  markRejectedTx(txid: string, reason: string): Promise<void>;
  listRejectedTxids(): Promise<string[]>;
  getBalance(): Promise<BalanceSummary>;
  close(): Promise<void>;
}

export interface Broadcaster {
  name: string;
  broadcast(payload: { txid: string; atomicBeef: Uint8Array; efHex: string; rawTxHex: string }): Promise<BroadcastVerdict>;
  queryStatus?(txid: string): Promise<BroadcastVerdict>;
}

export interface KeyProvider {
  getPrivateKey(): string | Uint8Array;
}

export interface DevWalletOptions {
  privateKey: string | Uint8Array | KeyProvider;
  network?: Network;
  store?: WalletStore;
  broadcasters?: Broadcaster[];
  broadcastStrategy?: 'untilSuccess' | 'all';
  messageboxUrl?: string;
  messageboxLookupUrl?: string;
  enableMessageboxLookup?: boolean;
  headers?: BlockHeader[];
  allowUnverifiedTestHeaders?: boolean;
  cryptoBackend?: 'auto' | 'wasm' | 'node' | { kind: string; deriveIdentity: (...args: any[]) => any; [key: string]: any };
  fetch?: typeof globalThis.fetch;
}

export class DevWallet {
  readonly network: Network;
  readonly store: WalletStore;
  constructor(options: DevWalletOptions);
  getIdentity(): { identityKey: string; p2pkhAddress: string; lockingScriptHex: string; network: Network; cryptoBackend: 'wasm' | 'node' };
  getBalance(): Promise<BalanceSummary>;
  syncHeaders(headers: BlockHeader[]): Promise<{ added: number }>;
  verifyBeefSpv(beefOrBase64: Uint8Array | string, options?: { subjectTxid?: string; network?: Network; headers?: BlockHeader[]; ignoreRejectedCache?: boolean }): Promise<VerifiedBeef>;
  verifyIncomingPayment(options: {
    atomicBeef?: Uint8Array | string;
    beefBase64?: string;
    subjectTxid?: string;
    senderIdentityKey?: string;
    derivationPrefix?: string;
    derivationSuffix?: string;
    expectedLockingScriptHex?: string;
    expectedOutputIndex?: number;
    minSatoshis?: number;
    headers?: BlockHeader[];
  }): Promise<{ verified: VerifiedBeef; txid: string; vout: number; satoshis: number; lockingScriptHex: string; atomicBeefBase64: string }>;
  internalizePayment(options: Parameters<DevWallet['verifyIncomingPayment']>[0]): Promise<{ verified: VerifiedBeef; utxo: UtxoRecord }>;
  importFundingUtxo(options: { atomicBeef?: Uint8Array | string; beefBase64?: string; vout?: number; derivationPrefix?: string; derivationSuffix?: string; senderIdentityKey?: string; expectedLockingScriptHex?: string; minSatoshis?: number; headers?: BlockHeader[] }): Promise<{ verified: VerifiedBeef; utxo: UtxoRecord }>;
  createPayout(options: {
    payoutId: string;
    recipientIdentityKey: string;
    satoshis: number;
    note?: string;
    feeRateSatPerKb?: number;
    broadcast?: boolean;
    deliver?: boolean;
    messageboxUrl?: string;
    encrypt?: boolean;
    derivationPrefix?: string;
    derivationSuffix?: string;
  }): Promise<PayoutRecord>;
  getPayoutStatus(payoutId: string): Promise<PayoutRecord | null>;
  listPayouts(filter?: { broadcastStatus?: BroadcastStatus; relayStatus?: RelayStatus; walletAcceptance?: WalletAcceptanceStatus }): Promise<PayoutRecord[]>;
  pollReceipts(options?: { messageboxUrl?: string }): Promise<{ receiptsCount: number; updatedPayouts: PayoutRecord[] }>;
  retryPending(options?: { messageboxUrl?: string; encrypt?: boolean }): Promise<{ retriedBroadcast: number; retriedDelivery: number; receiptsUpdated: number }>;
  close(): Promise<void>;
}

export class MemoryWalletStore implements WalletStore {
  upsertUtxo: WalletStore['upsertUtxo'];
  listSpendableUtxos: WalletStore['listSpendableUtxos'];
  reserveUtxos: WalletStore['reserveUtxos'];
  releaseReservations: WalletStore['releaseReservations'];
  commitSignedPayout: WalletStore['commitSignedPayout'];
  getPayout: WalletStore['getPayout'];
  getPayoutByTxid: WalletStore['getPayoutByTxid'];
  updatePayout: WalletStore['updatePayout'];
  listPayouts: WalletStore['listPayouts'];
  upsertHeader: WalletStore['upsertHeader'];
  listHeaders: WalletStore['listHeaders'];
  getHeader: WalletStore['getHeader'];
  markRejectedTx: WalletStore['markRejectedTx'];
  listRejectedTxids: WalletStore['listRejectedTxids'];
  getBalance: WalletStore['getBalance'];
  close: WalletStore['close'];
}

export class SqliteWalletStore implements WalletStore {
  constructor(dbPath?: string);
  upsertUtxo: WalletStore['upsertUtxo'];
  listSpendableUtxos: WalletStore['listSpendableUtxos'];
  reserveUtxos: WalletStore['reserveUtxos'];
  releaseReservations: WalletStore['releaseReservations'];
  commitSignedPayout: WalletStore['commitSignedPayout'];
  getPayout: WalletStore['getPayout'];
  getPayoutByTxid: WalletStore['getPayoutByTxid'];
  updatePayout: WalletStore['updatePayout'];
  listPayouts: WalletStore['listPayouts'];
  upsertHeader: WalletStore['upsertHeader'];
  listHeaders: WalletStore['listHeaders'];
  getHeader: WalletStore['getHeader'];
  markRejectedTx: WalletStore['markRejectedTx'];
  listRejectedTxids: WalletStore['listRejectedTxids'];
  getBalance: WalletStore['getBalance'];
  close: WalletStore['close'];
}

export const POSTGRES_SCHEMA_SQL: string;
export class PostgresWalletStore implements WalletStore {
  constructor(pool: { query: (sql: string, params?: unknown[]) => Promise<{ rows: any[] }>; connect: () => Promise<{ query: (sql: string, params?: unknown[]) => Promise<{ rows: any[] }>; release: () => void }> });
  migrate(): Promise<void>;
  upsertUtxo: WalletStore['upsertUtxo'];
  listSpendableUtxos: WalletStore['listSpendableUtxos'];
  reserveUtxos: WalletStore['reserveUtxos'];
  releaseReservations: WalletStore['releaseReservations'];
  commitSignedPayout: WalletStore['commitSignedPayout'];
  getPayout: WalletStore['getPayout'];
  getPayoutByTxid: WalletStore['getPayoutByTxid'];
  updatePayout: WalletStore['updatePayout'];
  listPayouts: WalletStore['listPayouts'];
  upsertHeader: WalletStore['upsertHeader'];
  listHeaders: WalletStore['listHeaders'];
  getHeader: WalletStore['getHeader'];
  markRejectedTx: WalletStore['markRejectedTx'];
  listRejectedTxids: WalletStore['listRejectedTxids'];
  getBalance: WalletStore['getBalance'];
  close: WalletStore['close'];
}

export function initWasmBackend(wasmModuleOrBytes?: WebAssembly.Module | ArrayBuffer | Uint8Array | { module: WebAssembly.Module | ArrayBuffer | Uint8Array }): any;
export function loadCryptoBackend(mode?: 'auto' | 'wasm' | 'node' | { kind: string; deriveIdentity: (...args: any[]) => any; [key: string]: any }): any;
export function arcadeBroadcaster(opts?: { url?: string; testnet?: boolean; apiKey?: string; timeoutMs?: number; name?: string; fetch?: typeof globalThis.fetch }): Broadcaster;
export function bitailsBroadcaster(opts?: { url?: string; timeoutMs?: number; name?: string; fetch?: typeof globalThis.fetch }): Broadcaster;
export function wocBroadcaster(opts?: { url?: string; testnet?: boolean; timeoutMs?: number; name?: string; fetch?: typeof globalThis.fetch }): Broadcaster;
export function customBroadcaster(opts: Broadcaster): Broadcaster;
export function defaultBroadcasters(opts?: { testnet?: boolean; fetch?: typeof globalThis.fetch }): Broadcaster[];
export function generateSampleBeefFixtures(): Array<{ id: string; description: string; expectedValid: boolean; expectedErrorCode: ErrorCodeValue | null; subjectTxid: string | null; network: Network; headers: BlockHeader[]; beefBase64: string; expectedMinedHeight: number | null }>;
export function signPaymentReceipt(args: { recipientPrivateKey: string | Uint8Array; senderIdentityKey: string; txid: string; outputIndex?: number; status: 'accepted' | 'rejected'; reason?: string; acceptedAt?: number }): { version: 1; txid: string; outputIndex: number; status: 'accepted' | 'rejected'; reason?: string; acceptedAt: number; recipientIdentityKey: string; signature: string };
export function verifyPaymentReceipt(args: { senderPrivateKey: string | Uint8Array; expectedRecipientIdentityKey?: string; receipt: any }): boolean;
