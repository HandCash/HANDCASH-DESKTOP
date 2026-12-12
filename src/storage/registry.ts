/**
 * Durable storage registry.
 *
 * Every persisted record has an owner, scope, and schema version here. New
 * versions append a migration; an existing migration is historical fact and
 * must never be rewritten.
 */
export type StorageScope = 'device' | 'chain' | 'wallet'
export type StorageRetention = 'authoritative' | 'rebuildable'

export type StorageDescriptor = Readonly<{
  key: string
  owner: string
  scope: StorageScope
  version: number
  /**
   * Omitted means authoritative: never evict merely to make another write fit.
   * `rebuildable` is reserved for caches whose source bytes remain in wallet
   * transactions/remittance or can be fetched again.
   */
  retention?: StorageRetention
}>

function defineStorage<const T extends StorageDescriptor>(descriptor: T): T {
  return Object.freeze(descriptor)
}

export const storageRegistry = Object.freeze({
  publicIdentities: defineStorage({
    key: 'handcash.publicIdentities.v1', owner: 'identity', scope: 'wallet', version: 2,
  }),
  issuerIdentities: defineStorage({
    key: 'handcash.issuerIdentities.v1', owner: 'identity', scope: 'chain', version: 1,
  }),
  identityProfiles: defineStorage({
    key: 'handcash.identityProfiles.v1', owner: 'identity', scope: 'chain', version: 1,
  }),
  identityCards: defineStorage({
    key: 'handcash.identityCards.v1', owner: 'identity', scope: 'chain', version: 1,
  }),
  identityCardsSent: defineStorage({
    key: 'handcash.identityCardsSent.v1', owner: 'identity', scope: 'wallet', version: 1,
    retention: 'rebuildable',
  }),
  verifiedIssuers: defineStorage({
    key: 'handcash.verifiedIssuers.v1', owner: 'identity', scope: 'device', version: 1,
    retention: 'rebuildable',
  }),
  serviceDirectory: defineStorage({
    key: 'handcash.serviceDirectory.v1', owner: 'identity', scope: 'device', version: 1,
    retention: 'rebuildable',
  }),
  toolboxDatabasePointer: defineStorage({
    key: 'handcash.toolboxDatabasePointer.v1:', owner: 'history', scope: 'device', version: 1,
  }),
  walletEngineMigration: defineStorage({
    key: 'handcash.wallet-engine-migration.v1:', owner: 'history', scope: 'device', version: 1,
  }),
  walletEngineSource: defineStorage({
    key: 'handcash.wallet-engine-source.v1:', owner: 'history', scope: 'device', version: 1,
  }),
  activity: defineStorage({
    key: 'handcash.brc100.appActivity',
    owner: 'activity',
    scope: 'wallet',
    version: 1,
  }),
  messages: defineStorage({
    key: 'handcash.messages.v1',
    owner: 'messages',
    scope: 'wallet',
    version: 1,
  }),
  /** Private notes, sealed per note (`notes/noteCrypto.ts`); never held in the clear. */
  privateNotes: defineStorage({
    key: 'handcash.notes.v1',
    owner: 'notes',
    scope: 'wallet',
    version: 1,
  }),
  connectedApps: defineStorage({
    key: 'handcash.brc100.connectedApps',
    owner: 'permissions',
    scope: 'wallet',
    version: 1,
  }),
  collectableProven: defineStorage({
    key: 'handcash.collectables.proven.v2',
    owner: 'collectables',
    scope: 'chain',
    version: 2,
  }),
  collectableProvenLegacy: defineStorage({
    key: 'handcash.collectables.proven.v1',
    owner: 'collectables',
    scope: 'chain',
    version: 1,
  }),
  collectableOrigins: defineStorage({
    key: 'handcash.collectables.originCommitments.v1',
    owner: 'collectables',
    scope: 'chain',
    version: 1,
  }),
  collectableGenesisAttempts: defineStorage({
    key: 'handcash.collectables.genesisAttempt.v1',
    owner: 'collectables',
    scope: 'chain',
    version: 1,
  }),
  collectableGenesisFailures: defineStorage({
    key: 'handcash.collectables.genesisFailure.v1',
    owner: 'collectables',
    scope: 'chain',
    version: 1,
  }),
  txLifecycle: defineStorage({
    key: 'handcash.wallet.txLifecycle.v1',
    owner: 'transactions',
    scope: 'wallet',
    version: 1,
  }),
  utxoLocks: defineStorage({
    key: 'handcash.wallet.utxoLocks.v1',
    owner: 'transactions',
    scope: 'wallet',
    version: 1,
  }),
  pendingMinerOutbox: defineStorage({
    key: 'handcash.wallet.pendingMinerOutbox.v1',
    owner: 'propagation',
    scope: 'wallet',
    version: 1,
  }),
  signedChequeArchive: defineStorage({
    key: 'handcash.wallet.signedChequeArchive.v1',
    owner: 'transactions',
    scope: 'wallet',
    version: 1,
  }),
  // Same `signedChequeArchive` prefix: both shells commit these to disk before
  // reporting success (`requiresCommittedWrite`, `DurableStorePlugin.COMMITTED`).
  signedChequeIndex: defineStorage({
    key: 'handcash.wallet.signedChequeArchive.v2.index',
    owner: 'transactions',
    scope: 'wallet',
    version: 2,
  }),
  signedChequeBodyPrefix: defineStorage({
    key: 'handcash.wallet.signedChequeArchive.v2.tx.',
    owner: 'transactions',
    scope: 'wallet',
    version: 2,
  }),
  pendingBrc29Outbox: defineStorage({
    key: 'handcash.brc29.pendingOutbox.v1',
    owner: 'propagation',
    scope: 'wallet',
    version: 1,
  }),
  pendingItemOutbox: defineStorage({
    key: 'handcash.item.pendingOutbox.v1',
    owner: 'propagation',
    scope: 'wallet',
    version: 1,
  }),
  importedLegacyOutpoints: defineStorage({
    key: 'handcash.brc100.importedLegacyOutpoints.v2',
    owner: 'chain-ingest',
    scope: 'wallet',
    version: 2,
  }),
  importedLegacyOutpointsLegacy: defineStorage({
    key: 'handcash.brc100.importedLegacyOutpoints.v1',
    owner: 'chain-ingest',
    scope: 'wallet',
    version: 1,
  }),
  derivedChangeEcho: defineStorage({
    key: 'handcash.brc100.derivedChangeEcho.v1',
    owner: 'local-state',
    scope: 'wallet',
    version: 1,
  }),
  custodyJournal: defineStorage({
    key: 'handcash.custodyJournal.v1',
    owner: 'custody',
    scope: 'wallet',
    version: 1,
  }),
  iptReservations: defineStorage({
    key: 'handcash.iptReservations.v1', owner: 'custody', scope: 'wallet', version: 1,
  }),
  iptBeacon: defineStorage({
    key: 'handcash.ipt.beacon:', owner: 'custody', scope: 'wallet', version: 1,
  }),
  noticeJournal: defineStorage({
    key: 'handcash.brc29.noticeJournal.v1',
    owner: 'propagation',
    scope: 'wallet',
    version: 1,
  }),
  transactionTelemetry: defineStorage({
    key: 'handcash.wallet.transactionTelemetry.v1',
    owner: 'telemetry',
    scope: 'wallet',
    version: 1,
  }),
  transactionTelemetryDurations: defineStorage({
    key: 'handcash.wallet.transactionTelemetryDurations.v1',
    owner: 'telemetry',
    scope: 'wallet',
    version: 1,
  }),
  blockHeaders: defineStorage({
    key: 'handcash.blockHeaders.v1',
    owner: 'chain',
    scope: 'chain',
    version: 1,
  }),
  appearance: defineStorage({
    key: 'handcash.appearance',
    owner: 'shell',
    scope: 'device',
    version: 1,
  }),
  friends: defineStorage({
    key: 'handcash.brc100.friends',
    owner: 'friends',
    scope: 'wallet',
    version: 1,
  }),
  callHistory: defineStorage({
    key: 'handcash.calls.history.v1',
    owner: 'calls',
    scope: 'wallet',
    version: 1,
  }),
  callSettings: defineStorage({
    key: 'handcash.calls.settings.v1',
    owner: 'calls',
    scope: 'device',
    version: 1,
  }),
  directSessionPrivacy: defineStorage({
    key: 'handcash.directSession.privacy.v1',
    owner: 'directSession',
    scope: 'device',
    version: 1,
  }),
  /** Retired prior-cloud-login flag; only reclaimed. Migration is the `cloudMigrationIntent` checkpoint. */
  retiredCloudPriorSession: defineStorage({
    key: 'handcash.cloud.priorSession.v1',
    owner: 'onboard',
    scope: 'device',
    version: 1,
    retention: 'rebuildable',
  }),
  cloudMigrationIntent: defineStorage({
    key: 'handcash.cloud.migrationIntent.v1',
    owner: 'onboard',
    scope: 'device',
    version: 1,
  }),
  blockedSenders: defineStorage({
    key: 'handcash.blockedSenders.v1',
    owner: 'friends',
    scope: 'wallet',
    version: 1,
  }),
  activitySeen: defineStorage({
    key: 'handcash.activitySeen.v2',
    owner: 'activity',
    scope: 'wallet',
    version: 2,
  }),
  activityJobTxids: defineStorage({
    key: 'handcash.activityJobTxids.v1',
    owner: 'activity',
    scope: 'wallet',
    version: 1,
    retention: 'rebuildable',
  }),
  collectablesList: defineStorage({
    key: 'handcash.collectables.list.v1',
    owner: 'collectables',
    scope: 'wallet',
    version: 1,
  }),
  collectablesSeeded: defineStorage({
    key: 'handcash.collectables.seeded.v1',
    owner: 'collectables',
    scope: 'wallet',
    version: 1,
  }),
  sentOutpoints: defineStorage({
    key: 'handcash.collectables.sentOutpoints.v1',
    owner: 'collectables',
    scope: 'wallet',
    version: 1,
  }),
  consumedOutpoints: defineStorage({
    key: 'handcash.collectables.consumedOutpoints.v1',
    owner: 'collectables',
    scope: 'wallet',
    version: 1,
  }),
  holdingsReconcile: defineStorage({
    key: 'handcash.holdings.reconcile.v1',
    owner: 'collectables',
    scope: 'wallet',
    version: 1,
  }),
  abandonedOutpoints: defineStorage({
    key: 'handcash.collectables.abandonedOutpoints.v1',
    owner: 'collectables',
    scope: 'wallet',
    version: 1,
  }),
  tokensList: defineStorage({
    key: 'handcash.tokens.list.v1',
    owner: 'tokens',
    scope: 'wallet',
    version: 1,
  }),
  importedOneSatOutpoints: defineStorage({
    key: 'handcash.brc100.importedOneSatOutpoints.v1',
    owner: 'chain-ingest',
    scope: 'wallet',
    version: 1,
  }),
  failedOneSatOutpoints: defineStorage({
    key: 'handcash.brc100.failedOneSatOutpoints.v1',
    owner: 'chain-ingest',
    scope: 'wallet',
    version: 1,
  }),
  pendingSend: defineStorage({
    key: 'handcash.brc100.pendingSend',
    owner: 'transactions',
    scope: 'wallet',
    version: 1,
  }),
  /** Retired BRC-150 proof cache; only reclaimed. The verdict lives in `collectableProven`. */
  remittance: defineStorage({
    key: 'handcash.brc150.remittance.v1',
    owner: 'collectables',
    scope: 'wallet',
    version: 1,
    retention: 'rebuildable',
  }),
  autoPay: defineStorage({
    key: 'handcash.brc100.autoPay',
    owner: 'permissions',
    scope: 'wallet',
    version: 1,
  }),
  autoPayReservations: defineStorage({
    key: 'handcash.autoPayReservations.v1',
    owner: 'permissions',
    scope: 'wallet',
    version: 1,
  }),
  spendingAuthorization: defineStorage({
    key: 'handcash.brc100.spendingAuthorization',
    owner: 'permissions',
    scope: 'wallet',
    version: 1,
  }),
  historyBackup: defineStorage({
    key: 'handcash.brc100.historyBackup.v1',
    owner: 'history-replica',
    scope: 'wallet',
    version: 1,
  }),
  emailRecovery: defineStorage({
    key: 'handcash.brc250.emailRecovery.v1',
    owner: 'custody',
    scope: 'wallet',
    version: 1,
  }),
  addedDevices: defineStorage({
    key: 'handcash.signin.addedDevices.v1',
    owner: 'custody',
    scope: 'wallet',
    version: 1,
  }),
  backupFormatsSaved: defineStorage({
    key: 'handcash.backup.formatsSaved.v1',
    owner: 'backup',
    scope: 'wallet',
    version: 1,
  }),
  walletConfig: defineStorage({
    key: 'handcash.brc100.walletConfig.v1',
    owner: 'setup',
    scope: 'wallet',
    version: 1,
  }),
  acceptedCoins: defineStorage({
    key: 'handcash.acceptedCoins.v1',
    owner: 'setup',
    scope: 'wallet',
    version: 1,
  }),
  backupConfirmed: defineStorage({
    key: 'handcash.brc100.backupConfirmed',
    owner: 'backup',
    scope: 'wallet',
    version: 1,
  }),
  historyBackupConfirmed: defineStorage({
    key: 'handcash.brc100.historyBackupConfirmed',
    owner: 'backup',
    scope: 'wallet',
    version: 1,
  }),
  brc140IssuedSet: defineStorage({
    key: 'handcash.brc140.issuedSet.v1:',
    owner: 'backup',
    scope: 'device',
    version: 1,
  }),
  backupDeferred: defineStorage({
    key: 'handcash.brc100.backupDeferred',
    owner: 'backup',
    scope: 'wallet',
    version: 1,
  }),
  migrationTxids: defineStorage({
    key: 'handcash.brc100.migrationTxids',
    owner: 'migration',
    scope: 'wallet',
    version: 1,
  }),
  phraseSweepCursor: defineStorage({
    key: 'handcash.brc100.phraseSweepItemCursor.v1',
    owner: 'chain-ingest',
    scope: 'wallet',
    version: 1,
  }),
  /** Append-only chosen item work; signed transactions belong to the outbox. */
  importCheckpoint: defineStorage({
    key: 'handcash.import-checkpoint.v1',
    owner: 'legacy-import',
    scope: 'wallet',
    version: 1,
  }),
  /** Import section: legacy key sets, AES-GCM sealed under the account root. */
  importedSources: defineStorage({
    key: 'handcash.import.sources.v1',
    owner: 'legacy-import',
    scope: 'wallet',
    version: 1,
  }),
  /** IndexedDB: each saved source's item list, shelved by issuer — the index's view, keyed by source id. */
  activityLedger: defineStorage({
    key: 'handcash-brc100-activity-ledger',
    owner: 'activity',
    scope: 'wallet',
    version: 1,
    retention: 'rebuildable',
  }),
  /** IndexedDB: the txids each transaction spends from, keyed by its own txid. Chain fact; rebuilt from raw bytes. */
  txParents: defineStorage({
    key: 'handcash-brc100-tx-parents',
    owner: 'custody',
    scope: 'chain',
    version: 1,
    retention: 'rebuildable',
  }),
  /** IndexedDB: BRC-255 transactions in Extended Format, validated (txid, asset) pairs and deploy locations. Chain facts. */
  bntChain: defineStorage({
    key: 'handcash-brc100-bnt',
    owner: 'tokens',
    scope: 'chain',
    version: 1,
    retention: 'rebuildable',
  }),
  /** BNT outbox, per-peer proof frontier and issued-asset records. */
  bnt: defineStorage({
    key: 'handcash.bnt.v1',
    owner: 'tokens',
    scope: 'wallet',
    version: 1,
  }),
  /** IndexedDB: the wallet's Litecoin header chain from the shipped checkpoint (hashes only), for BRC-255 burial checks. Chain facts. */
  ltcHeaders: defineStorage({
    key: 'handcash-ltc-headers',
    owner: 'tokens',
    scope: 'chain',
    version: 1,
    retention: 'rebuildable',
  }),
  /** Earlier builds' wLTC record; read once to carry its coins and payments over to `ltc`. */
  wltc: defineStorage({
    key: 'handcash.wltc.v1',
    owner: 'tokens',
    scope: 'wallet',
    version: 1,
  }),
  ltc: defineStorage({
    key: 'handcash.ltc.v1',
    owner: 'balance',
    scope: 'wallet',
    version: 1,
  }),
  /** IndexedDB: the wallet's Bitcoin Cash header chain from the shipped checkpoint (hashes only), for BRC-213 burial checks. Chain facts. */
  bchHeaders: defineStorage({
    key: 'handcash-bch-headers',
    owner: 'tokens',
    scope: 'chain',
    version: 1,
    retention: 'rebuildable',
  }),
  /** Native Bitcoin Cash coins and payments of the active account (BRC-213). */
  bch: defineStorage({
    key: 'handcash.bch.v1',
    owner: 'balance',
    scope: 'wallet',
    version: 1,
  }),
  /** Cached Arc USD (Circle USDC on Arc) spendable atoms for the open account. */
  arcUsd: defineStorage({
    key: 'handcash.arcUsd.v1',
    owner: 'balance',
    scope: 'wallet',
    version: 1,
  }),
  /** Lab wrap claim ledger: Arc USDC deposits credited as local BSV claim units. */
  arcUsdWrap: defineStorage({
    key: 'handcash.arcUsdWrap.v1',
    owner: 'balance',
    scope: 'wallet',
    version: 1,
  }),
  /** Cached Solana (SOL + SPL token) balances for the open account. */
  solana: defineStorage({
    key: 'handcash.solana.v1',
    owner: 'balance',
    scope: 'wallet',
    version: 1,
  }),
  /** User-configured direct Solana JSON-RPC endpoint (Settings -> Labs). */
  solanaRpcUrl: defineStorage({
    key: 'handcash.solana.rpcUrl.v1',
    owner: 'settings',
    scope: 'device',
    version: 1,
  }),
  /** IndexedDB: the wallet's Bitcoin header chain from the shipped checkpoint (hashes only), for BRC-213 burial checks. Chain facts. */
  btcHeaders: defineStorage({
    key: 'handcash-btc-headers',
    owner: 'tokens',
    scope: 'chain',
    version: 1,
    retention: 'rebuildable',
  }),
  /** Native Bitcoin coins and payments of the active account (BRC-213). */
  btc: defineStorage({
    key: 'handcash.btc.v1',
    owner: 'balance',
    scope: 'wallet',
    version: 1,
  }),
  /** IndexedDB: the wallet's Dogecoin header chain from the shipped checkpoint (hashes only), for BRC-213 burial checks. Chain facts. */
  dogeHeaders: defineStorage({
    key: 'handcash-doge-headers',
    owner: 'tokens',
    scope: 'chain',
    version: 1,
    retention: 'rebuildable',
  }),
  /** Native Dogecoin coins and payments of the active account (BRC-213). */
  doge: defineStorage({
    key: 'handcash.doge.v1',
    owner: 'balance',
    scope: 'wallet',
    version: 1,
  }),
  /** The protocols record this account last published, so it is signed and sent once per change. */
  walletProtocols: defineStorage({
    key: 'handcash.walletProtocols.v1',
    owner: 'identity',
    scope: 'wallet',
    version: 1,
    retention: 'rebuildable',
  }),
  swaps: defineStorage({
    key: 'handcash.swaps.v1',
    owner: 'balance',
    scope: 'wallet',
    version: 1,
  }),
  /** Wallet-to-wallet swaps in flight (terms, locks, claims, refunds) and the offers this account published. */
  swapSettle: defineStorage({
    key: 'handcash.swapSettle.v1',
    owner: 'balance',
    scope: 'wallet',
    version: 1,
  }),
  importItems: defineStorage({
    key: 'handcash.import-items',
    owner: 'legacy-import',
    scope: 'device',
    version: 2,
    retention: 'rebuildable',
  }),
  listingAuthorizations: defineStorage({
    key: 'handcash.market.listingAuthorizations.v2',
    owner: 'market',
    scope: 'wallet',
    version: 2,
  }),
  marketPending: defineStorage({
    key: 'handcash.market.pending.v2',
    owner: 'market',
    scope: 'wallet',
    version: 2,
  }),
  marketResponses: defineStorage({
    key: 'handcash.market.responses.v2',
    owner: 'market',
    scope: 'wallet',
    version: 2,
  }),
  itemReceiveAnnounced: defineStorage({
    key: 'handcash.items.receiveAnnounced.v1',
    owner: 'collectables',
    scope: 'wallet',
    version: 1,
  }),
  claimedHandle: defineStorage({
    key: 'handcash.brc169.claimedHandle.v1',
    owner: 'identity',
    scope: 'wallet',
    version: 1,
  }),
  handlePurchases: defineStorage({
    key: 'handcash.handleMarket.purchases.v1',
    owner: 'identity',
    scope: 'wallet',
    version: 1,
  }),
  utxoHealCheckpoint: defineStorage({
    key: 'handcash.utxoHeal.checkpoint.v1',
    owner: 'local-state',
    scope: 'wallet',
    version: 1,
  }),
  backupWatchdog: defineStorage({
    key: 'handcash.cloudBackup.watchdog.v1',
    owner: 'history-replica',
    scope: 'wallet',
    version: 1,
  }),
  /** Developer keys and their server wallets (v1/v2 held one server wallet). */
  devKeys: defineStorage({
    key: 'handcash.serverWallet.ledger.v1',
    owner: 'server-wallet',
    scope: 'wallet',
    version: 1,
  }),
  vaultSealStatus: defineStorage({
    key: 'handcash.brc100.vaultSealStatus',
    owner: 'custody',
    scope: 'wallet',
    version: 1,
  }),
  /** Outputs a counterparty was given in a package their box accepted. */
  proofFrontier: defineStorage({
    key: 'handcash.proofFrontier.v1',
    owner: 'tokens',
    scope: 'chain',
    version: 1,
    retention: 'rebuildable',
  }),
  /** Retired token caches an upgraded profile may still hold; only reclaimed. */
  retiredTokenIcons: defineStorage({
    key: 'handcash.bsv21.tokenIcons',
    owner: 'tokens',
    scope: 'chain',
    version: 1,
    retention: 'rebuildable',
  }),
  retiredTokenGenesis: defineStorage({
    key: 'handcash.tokenGenesis.v1',
    owner: 'tokens',
    scope: 'chain',
    version: 1,
    retention: 'rebuildable',
  }),
  retiredTokenLineage: defineStorage({
    key: 'handcash.tokenLineage.v1',
    owner: 'tokens',
    scope: 'chain',
    version: 1,
    retention: 'rebuildable',
  }),
  retiredTokenFilingMoved: defineStorage({
    key: 'handcash.p2pft.legacyMoved.v1',
    owner: 'tokens',
    scope: 'chain',
    version: 1,
    retention: 'rebuildable',
  }),
  retiredHctOutbox: defineStorage({
    key: 'handcash.hct.v1',
    owner: 'tokens',
    scope: 'chain',
    version: 1,
    retention: 'rebuildable',
  }),
  itemArt: defineStorage({
    key: 'handcash.itemArt.v1',
    owner: 'collectables',
    scope: 'chain',
    version: 1,
    retention: 'rebuildable',
  }),
  inscriptionResolution: defineStorage({
    key: 'handcash.inscriptionResolution.v1',
    owner: 'collectables',
    scope: 'chain',
    version: 1,
  }),
  inscriptionMiss: defineStorage({
    key: 'handcash.inscriptionMiss.v1',
    owner: 'collectables',
    scope: 'chain',
    version: 1,
    retention: 'rebuildable',
  }),
  /** First sight of each held one-sat; "arriving" only shortly after. */
  inscriptionHeldSeen: defineStorage({
    key: 'handcash.inscriptionHeldSeen.v1',
    owner: 'collectables',
    scope: 'chain',
    version: 1,
  }),
  rawTxMiss: defineStorage({
    key: 'handcash.rawTx.miss.v1',
    owner: 'chain',
    scope: 'chain',
    version: 1,
  }),
  createdBeefIndex: defineStorage({
    key: 'handcash.createdBeef.index',
    owner: 'chain',
    scope: 'chain',
    version: 1,
  }),
  appLogCurrent: defineStorage({
    key: 'handcash.applog.current.v1',
    owner: 'diagnostics',
    scope: 'device',
    version: 1,
  }),
  appLogPrevious: defineStorage({
    key: 'handcash.applog.previous.v1',
    owner: 'diagnostics',
    scope: 'device',
    version: 1,
  }),
  sfx: defineStorage({
    key: 'handcash.sfx.enabled',
    owner: 'shell',
    scope: 'device',
    version: 1,
  }),
  labs: defineStorage({
    key: 'handcash.labs.v1',
    owner: 'labs',
    scope: 'device',
    version: 1,
  }),
  logsUploadUrl: defineStorage({
    key: 'handcash.logs.uploadUrl',
    owner: 'diagnostics',
    scope: 'device',
    version: 1,
  }),
  updateMode: defineStorage({
    key: 'handcash.update.mode',
    owner: 'shell',
    scope: 'device',
    version: 1,
  }),
  vault: defineStorage({
    key: 'handcash.brc100.vault.v1',
    owner: 'custody',
    scope: 'device',
    version: 1,
  }),
  vaultBackup: defineStorage({
    key: 'handcash.brc100.vault.backup.v1',
    owner: 'custody',
    scope: 'device',
    version: 1,
  }),
  vaultAudit: defineStorage({
    key: 'handcash.brc100.vault.audit.v1',
    owner: 'custody',
    scope: 'device',
    version: 1,
  }),
  legacyChat: defineStorage({
    key: 'handcash.brc100.chat.v1',
    owner: 'messages',
    scope: 'wallet',
    version: 1,
  }),
  legacyAllowedOrigins: defineStorage({
    key: 'handcash.brc100.allowedOrigins',
    owner: 'permissions',
    scope: 'wallet',
    version: 1,
  }),
  bsvUsd: defineStorage({
    key: 'handcash.brc100.bsvUsd',
    owner: 'market-data',
    scope: 'device',
    version: 1,
  }),
  bsvMarket: defineStorage({
    key: 'handcash.brc100.bsvMarket',
    owner: 'market-data',
    scope: 'device',
    version: 1,
  }),
  arcUsdMarket: defineStorage({
    key: 'handcash.brc100.arcUsdMarket',
    owner: 'market-data',
    scope: 'device',
    version: 1,
  }),
  ltcMarket: defineStorage({
    key: 'handcash.brc100.ltcMarket',
    owner: 'market-data',
    scope: 'device',
    version: 1,
  }),
  bchMarket: defineStorage({
    key: 'handcash.brc100.bchMarket',
    owner: 'market-data',
    scope: 'device',
    version: 1,
  }),
  btcMarket: defineStorage({
    key: 'handcash.brc100.btcMarket',
    owner: 'market-data',
    scope: 'device',
    version: 1,
  }),
  dogeMarket: defineStorage({
    key: 'handcash.brc100.dogeMarket',
    owner: 'market-data',
    scope: 'device',
    version: 1,
  }),
  solMarket: defineStorage({
    key: 'handcash.brc100.solMarket',
    owner: 'market-data',
    scope: 'device',
    version: 1,
  }),
  networkDisabled: defineStorage({
    key: 'handcash.network.disabled',
    owner: 'custody',
    scope: 'device',
    version: 1,
  }),
  deviceLockMode: defineStorage({
    key: 'handcash.brc100.deviceLock.mode',
    owner: 'custody',
    scope: 'device',
    version: 1,
  }),
  vaultOpenSecret: defineStorage({
    key: 'handcash.brc100.vault.openSecret.v1',
    owner: 'custody',
    scope: 'device',
    version: 1,
  }),
  deviceId: defineStorage({
    key: 'handcash.brc100.deviceId.v1',
    owner: 'device-mesh',
    scope: 'device',
    version: 1,
  }),
  deviceWallets: defineStorage({
    key: 'handcash.brc100.deviceWallets.v1',
    owner: 'device-mesh',
    scope: 'device',
    version: 1,
  }),
  selectedDeviceWallet: defineStorage({
    key: 'handcash.brc100.selectedDeviceWallet.v1',
    owner: 'device-mesh',
    scope: 'device',
    version: 1,
  }),
  deviceKeyBackups: defineStorage({
    key: 'handcash.brc100.deviceKeyBackups.v1',
    owner: 'device-mesh',
    scope: 'device',
    version: 1,
  }),
  deviceKeySparesGiven: defineStorage({
    key: 'handcash.brc100.deviceKeySparesGiven.v1',
    owner: 'device-mesh',
    scope: 'device',
    version: 1,
  }),
  deviceKeySparesReceived: defineStorage({
    key: 'handcash.brc100.deviceKeySparesReceived.v1',
    owner: 'device-mesh',
    scope: 'device',
    version: 1,
  }),
  arcadeCallbackToken: defineStorage({
    key: 'handcash.arcade.callbackToken.v1',
    owner: 'arcade',
    scope: 'device',
    version: 1,
  }),
  arcadeLastEventId: defineStorage({
    key: 'handcash.arcade.sse.lastEventId.v1',
    owner: 'arcade',
    scope: 'device',
    version: 1,
  }),
  arcadeSubmit: defineStorage({
    key: 'handcash.wallet.arcadeSubmit.v1',
    owner: 'chain',
    scope: 'chain',
    version: 1,
  }),
  arcadeRejected: defineStorage({
    key: 'handcash.wallet.arcadeRejected.v1',
    owner: 'chain',
    scope: 'chain',
    version: 1,
  }),
  arcadeLanded: defineStorage({
    key: 'handcash.wallet.arcadeLanded.v1',
    owner: 'chain',
    scope: 'chain',
    version: 1,
  }),
  clearedCoins: defineStorage({
    key: 'handcash.wallet.clearedCoins.v1',
    owner: 'chain',
    scope: 'chain',
    version: 1,
  }),
  certifiedTx: defineStorage({
    key: 'handcash.wallet.certifiedTx.v1',
    owner: 'chain',
    scope: 'chain',
    version: 1,
  }),
  peerDeviceSpends: defineStorage({
    key: 'handcash.wallet.peerDeviceSpends.v1',
    owner: 'history-replica',
    scope: 'wallet',
    version: 1,
  }),
  ghostTx: defineStorage({
    key: 'handcash.wallet.ghostTx.v1',
    owner: 'chain',
    scope: 'chain',
    version: 1,
  }),
  inboundHintFirstSeen: defineStorage({
    key: 'handcash.wallet.inboundHintFirstSeen.v1',
    owner: 'messagebox',
    scope: 'chain',
    version: 1,
  }),
  inboundHintLastFail: defineStorage({
    key: 'handcash.wallet.inboundHintLastFail.v1',
    owner: 'messagebox',
    scope: 'chain',
    version: 1,
  }),
  receiptBeefMiss: defineStorage({
    key: 'handcash.market.receiptBeefMiss.v1',
    owner: 'market',
    scope: 'chain',
    version: 1,
  }),
  deadCoinSettledSpenders: defineStorage({
    key: 'handcash.deadCoins.settledSpenders.v1',
    owner: 'chain',
    scope: 'chain',
    version: 1,
  }),
  deadCoinNotOnChainSpenders: defineStorage({
    key: 'handcash.deadCoins.notOnChainSpenders.v1',
    owner: 'chain',
    scope: 'chain',
    version: 1,
  }),
  balanceLastTrusted: defineStorage({
    key: 'handcash.balance.lastTrusted',
    owner: 'balance',
    scope: 'wallet',
    version: 1,
  }),
  balanceLastTrustedPrefix: defineStorage({
    key: 'handcash.balance.lastTrusted:',
    owner: 'balance',
    scope: 'wallet',
    version: 1,
  }),
  displayCurrency: defineStorage({
    key: 'handcash.brc100.displayCurrency',
    owner: 'shell',
    scope: 'device',
    version: 1,
  }),
  fiatCurrency: defineStorage({
    key: 'handcash.brc100.fiatCurrency',
    owner: 'shell',
    scope: 'device',
    version: 1,
  }),
  createdBeefPrefix: defineStorage({
    key: 'handcash.createdBeef.',
    owner: 'chain',
    scope: 'chain',
    version: 1,
  }),
  vaultAccountsPrefix: defineStorage({
    key: 'handcash.vault-accounts.v1:',
    owner: 'custody',
    scope: 'device',
    version: 1,
  }),
  /** Accounts taken elsewhere whose changes since their last upload still owe a handover (draft BRC-249). */
  accountHandoverPending: defineStorage({
    key: 'handcash.account-handover.pending.v1',
    owner: 'custody',
    scope: 'device',
    version: 1,
  }),
  /** Sub-accounts this install sealed to another person's identity (never spend again). */
  accountSendGifted: defineStorage({
    key: 'handcash.account-send.gifted.v1',
    owner: 'custody',
    scope: 'device',
    version: 1,
  }),
  /** Account-send packages opened here and not yet installed as a vault. */
  accountSendPending: defineStorage({
    key: 'handcash.account-send.pending.v1',
    owner: 'custody',
    scope: 'device',
    version: 1,
  }),
  collectionViewPrefix: defineStorage({
    key: 'handcash.brc100.collectionView',
    owner: 'shell',
    scope: 'device',
    version: 1,
  }),
  pendingIdbWipe: defineStorage({
    key: 'handcash.brc100.pendingIdbWipe',
    owner: 'custody',
    scope: 'device',
    version: 1,
  }),
  trustholderEnrollmentsLegacy: defineStorage({
    key: 'handcash.brc100.trustholderEnrollments.v1',
    owner: 'setup',
    scope: 'device',
    version: 1,
  }),
  trustholderSharePlanLegacy: defineStorage({
    key: 'handcash.brc100.trustholderSharePlan.v1',
    owner: 'setup',
    scope: 'device',
    version: 1,
  }),
  durableStoreProbe: defineStorage({
    key: 'handcash.durableStore.probe.v1',
    owner: 'shell',
    scope: 'device',
    version: 1,
  }),
  bsvHeaders: defineStorage({
    key: 'handcash.bsv.headers.v1',
    owner: 'chain',
    scope: 'chain',
    version: 1,
    retention: 'rebuildable',
  }),
  bsvReceiveAddresses: defineStorage({
    key: 'handcash.bsv.receiveAddresses.v1',
    owner: 'custody',
    scope: 'wallet',
    version: 1,
  }),
  consolidationPolicy: defineStorage({
    key: 'handcash.wallet.consolidationPolicy.v1',
    owner: 'transactions',
    scope: 'device',
    version: 1,
  }),
})

export type VersionedEnvelope<T> = Readonly<{
  v: number
  data: T
}>

export type StorageMigration = Readonly<{
  from: number
  to: number
  migrate(data: unknown): unknown
}>

/** Apply an append-only migration chain, refusing gaps and downgrades. */
export function migrateEnvelope<T>(
  envelope: VersionedEnvelope<unknown>,
  targetVersion: number,
  migrations: readonly StorageMigration[],
  parse: (data: unknown) => T,
): VersionedEnvelope<T> {
  if (envelope.v > targetVersion) {
    throw new Error(`Storage version ${envelope.v} is newer than ${targetVersion}`)
  }
  let version = envelope.v
  let data = envelope.data
  while (version < targetVersion) {
    const step = migrations.find((candidate) => candidate.from === version)
    if (!step || step.to !== version + 1) {
      throw new Error(`Missing storage migration ${version} → ${version + 1}`)
    }
    data = step.migrate(data)
    version = step.to
  }
  return Object.freeze({ v: version, data: parse(data) })
}
