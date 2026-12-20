import { errorText } from "./errorText";
import { appDisplayName, normalizeAppHost } from "./appIdentity";
import {
  accountLocalKey,
  accountLocalKeyFor,
  peekAccountLocalKeyScope,
  type BoundAccountKeyScope,
} from "./accountLocalKeys";
import { durableGetItem, durableSetItem } from "./durableStorage";
import { storageRegistry } from "../storage/registry";
import { COIN_INFO, isCoinChain, type CoinChain } from "./coins/coinChains";
import { getItemArtDataUrl } from "./localItemArt";
import { isGhostTxSuppressed, suppressedGhostTxids } from "./ghostTxSuppress";
import { txHadArcadeSubmitContact } from "./arcadeSubmitGuard";
import { shouldYieldChainIngestToSpend } from "./walletCoordinator";
import { announceSpendCompleted } from "./spendAnnounce";
import { adoptWalletActionId, liveAction, walletAction } from "./actionLifecycle";
import {
  ledgerActivityById,
  ledgerActivitySnapshot,
  ledgerTimeOfTxid,
  scheduleActivityLedgerRefresh,
  subscribeActivityLedger,
} from "./activityLedger";
import {
  isItemMigrateTxDescription,
  jobIndexGeneration,
  jobOfTxid,
} from "./activityJobIndex";
import { JOB_GROUP_PREFIX } from "../machines/walletJobMachine";

const STORAGE_KEY_BASE = storageRegistry.activity.key;

function activityStorageKey(owner?: BoundAccountKeyScope): string {
  return owner
    ? accountLocalKeyFor(STORAGE_KEY_BASE, owner)
    : accountLocalKey(STORAGE_KEY_BASE);
}

/** Money moves plus non-tx wallet actions (connect, deny, add friend, …). */
export type ActivityKind = "spent" | "earned" | "event";

/**
 * In-flight ingest / authenticity. Absent = settled (legacy rows).
 * `failed` is terminal: the send never reached a txid and the row keeps the reason.
 */
export type ActivityStatus = "pending" | "complete" | "failed";

/** Collectable / NFT / fungible remittance attached to an activity row. */
export type ActivityItem = {
  name: string;
  /** NFT origin, or the token id when {@link tokenId} is set. */
  origin: string;
  outpoint?: string;
  imageUrl?: string;
  app?: string;
  /** When set, this row is a token (not a 1Sat collectable). */
  tokenId?: string;
  /** Integer token units; formatted with {@link dec}. */
  amt?: string;
  /** Deploy decimals for {@link amt} (0–18). */
  dec?: number;
  /** Icon inscription outpoint (`txid_vout`) when known. */
  icon?: string;
  /** Set when the quantity is a native coin (BRC-213): LTC or BCH rows, or an earlier build's wLTC token (`ltc`). */
  backedBy?: CoinChain;
};

/** Structured data required to retry the exact same spend without guessing. */
export type ActivityRetry =
  | {
      kind: "send-collectable";
      outpoint: string;
      toAddress: string;
      recipientIdentityKey?: string;
      friendLabel?: string;
    }
  | {
      kind: "send-bsv";
      toAddress: string;
      satoshis: number;
      recipientIdentityKey?: string;
      friendLabel?: string;
    };

export type ActivityEntry = {
  id: string;
  origin: string;
  kind: ActivityKind;
  sats: number;
  at: number;
  method: string;
  note?: string;
  txid?: string;
  /** Present when this row is an item transfer, not a BSV payment. */
  item?: ActivityItem;
  /** Receiving / verifying — Activity shows the row before internalize finishes. */
  status?: ActivityStatus;
  /** Links an in-flight outbound send until a txid lands. */
  pendingId?: string;
  /**
   * Links the legs of one multi-item send before any of them has a txid.
   *
   * A batch transfer writes one pending row per collectable, and until the
   * transaction is signed there is no txid to fold them by — so 25 foxes read
   * as 25 unrelated Sending… rows. This is that transaction's identity while it
   * is in flight; the txid takes over once it lands.
   */
  sendGroupId?: string;
  /** Why a `failed` row failed — shown in Activity so a dead send is never silent. */
  failureReason?: string;
  /** Present only when the original action can be reconstructed safely. */
  retry?: ActivityRetry;
  /** Irreversible asset destruction economics (not a send/payment). */
  burn?: ActivityBurn;
  /** Set when the row is hidden from Activity but kept for heal / backup. */
  archivedAt?: number;
  /** Sender's wallet identity key on a peer receive; Activity shows the profile it presented. */
  from?: string;
  /** Set on the row that names a swap; projected from the swap stores, never stored. */
  swap?: ActivitySwap;
};

/** `sendGroupId` of a swap's row and of every transaction folded under it. */
export const SWAP_ACTIVITY_PREFIX = "swap:";

/** A swap as its Activity row shows it (`swapView.ts`), JSON-safe. */
export type ActivitySwap = {
  /** `direct:<swapId>` or `exolix:<exchange id>`. */
  id: string;
  route: "direct" | "exolix";
  from: CoinChain | "bsv" | "arc-usd";
  to: CoinChain | "bsv" | "arc-usd";
  state: string;
  tone: "done" | "moving" | "returned" | "stopped";
  /** "Swapped BSV for LTC": the verb says where it stands, like every other row. */
  title: string;
  status: string;
  /** What this wallet receives, in units of `to` (8 decimals). */
  receive: string;
  /** The lock the swap waits on to be buried, counted toward the depth its reader needs. */
  confirming?: { chain: CoinChain | "bsv" | "arc-usd"; counted: number; needed: number };
  /** This wallet's signature is the swap's next move: the deadline auto-lock waits to, null mid-step. */
  signs?: { until: number | null };
};

function normalizeIdentityKeyField(value: unknown): string | undefined {
  if (typeof value !== "string") return undefined;
  const key = value.trim().toLowerCase();
  return /^0[23][0-9a-f]{64}$/.test(key) ? key : undefined;
}

/**
 * Everything about a row that changes what the UI decides, as one string.
 *
 * `getActivityById` rebuilds the row object on every notification, so a screen
 * that keys an effect on the object re-runs on every unrelated activity write.
 * When that effect also *causes* a write, the two chase each other until React
 * gives up ("Maximum update depth exceeded"). Compare this instead: identical
 * signature means nothing a screen cares about moved.
 */
export function activityRowSignature(entry: ActivityEntry): string {
  return JSON.stringify([
    entry.id, entry.origin, entry.kind, entry.status, entry.txid, entry.at,
    entry.sats, entry.method, entry.note, entry.failureReason, entry.archivedAt,
    entry.pendingId, entry.sendGroupId, entry.item, entry.burn, entry.retry,
    entry.from,
  ]);

}

/** True when two reads of the same row are interchangeable for the UI. */
export function sameActivityRow(
  a: ActivityEntry | null,
  b: ActivityEntry | null
): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  return activityRowSignature(a) === activityRowSignature(b);
}

export type ActivityBurn = {
  asset: "token" | "1sat";
  destroyedAmount: string;
  recoveredSatoshis?: number;
  feeSatoshis?: number;
};

/** Keeps stored reasons short enough that one row cannot bloat history. */
const MAX_FAILURE_REASON = 240;

export function normalizeFailureReason(reason: unknown): string | undefined {
  const trimmed = errorText(reason).replace(/\s+/g, " ").trim();
  if (!trimmed || trimmed === "[object Object]") return undefined;
  return trimmed.length > MAX_FAILURE_REASON
    ? `${trimmed.slice(0, MAX_FAILURE_REASON - 1)}…`
    : trimmed;
}

const ACTIVITY_KINDS = new Set<ActivityKind>(["spent", "earned", "event"]);

export type AppMoneySummary = {
  spent24h: number;
  earned24h: number;
  spentAll: number;
  earnedAll: number;
};

/** Origin used for in-wallet Send / Receive (not a connected app). */
export const WALLET_ACTIVITY_ORIGIN = "handcash";

type ActivityListener = () => void;

const listeners = new Set<ActivityListener>();
const DAY_MS = 24 * 60 * 60_000;

/**
 * Last parse, keyed by the exact stored string.
 *
 * History runs to 2000 rows and nearly every read here scans the whole list, so
 * re-parsing per call showed up as UI stall. Callers must treat the result as
 * read-only — it is shared.
 */
let parsedRaw: string | null = null;
let parsedEntries: ActivityEntry[] = [];
/** The job index a parse filtered against; a newly filed job leg reparses. */
let parsedJobGeneration = -1;

/**
 * Ledger written inside {@link batchActivityWrites}, not yet durable. Every
 * write re-encodes the whole ledger, so one row per item of a bulk send was
 * n full encodes in one task; the batch makes it one.
 */
let batchDepth = 0;
let batched: { key: string; entries: ActivityEntry[]; owner?: BoundAccountKeyScope } | null =
  null;

/**
 * Rows a full store refused, held for this session.
 *
 * A refused write used to retry with half the rows until one landed — and a
 * one-row write always lands, because it replaces the larger stored value.
 * On a full origin every new action therefore wiped the stored history down
 * to itself: issuing PAIR right after DEMO left only PAIR. The stored copy
 * now stays as it was, the feed reads the full list from here, and the next
 * write that lands persists all of it.
 */
let unsaved: { key: string; entries: ActivityEntry[] } | null = null;

/** Run synchronous Activity writes as one durable write. */
export function batchActivityWrites<T>(fn: () => T): T {
  batchDepth += 1;
  try {
    return fn();
  } finally {
    batchDepth -= 1;
    if (batchDepth === 0) flushBatchedActivity();
  }
}

function flushBatchedActivity(): void {
  const pending = batched;
  batched = null;
  if (pending) writeDurable(pending.entries, pending.owner);
}

function readAll(owner?: BoundAccountKeyScope): ActivityEntry[] {
  if (batched && batched.key === activityStorageKey(owner)) return batched.entries;
  if (unsaved && unsaved.key === activityStorageKey(owner)) return unsaved.entries;
  try {
    const raw = durableGetItem(activityStorageKey(owner));
    if (!raw) return [];
    if (raw === parsedRaw && parsedJobGeneration === jobIndexGeneration()) {
      return parsedEntries;
    }
    const decoded = JSON.parse(raw) as unknown;
    // v0 was a bare array. Preserve it forever as an explicit migration input;
    // all new writes use the registry-owned versioned envelope.
    const parsed = Array.isArray(decoded)
      ? decoded
      : decoded &&
        typeof decoded === "object" &&
        (decoded as { v?: unknown }).v === storageRegistry.activity.version &&
        Array.isArray((decoded as { data?: unknown }).data)
      ? (decoded as { data: unknown[] }).data
      : null;
    if (!parsed) return [];
    const entries = parsed
      .filter((e): e is ActivityEntry => {
        if (!e || typeof e !== "object") return false;
        const row = e as ActivityEntry;
        return (
          typeof row.origin === "string" &&
          typeof row.sats === "number" &&
          typeof row.at === "number" &&
          ACTIVITY_KINDS.has(row.kind) &&
          typeof row.method === "string"
        );
      })
      .map((e): ActivityEntry => {
        const row = e as ActivityEntry;
        const item = normalizeActivityItem(row.item);
        const status: ActivityStatus | undefined =
          row.status === "pending"
            ? "pending"
            : row.status === "failed"
            ? "failed"
            : undefined;
        const pendingId =
          typeof row.pendingId === "string" && row.pendingId.trim()
            ? row.pendingId.trim()
            : undefined;
        const failureReason =
          status === "failed"
            ? normalizeFailureReason(row.failureReason)
            : undefined;
        const retry = normalizeActivityRetry(row.retry);
        const archivedAt =
          typeof row.archivedAt === "number" &&
          Number.isFinite(row.archivedAt) &&
          row.archivedAt > 0
            ? Math.trunc(row.archivedAt)
            : undefined;
        const from = normalizeIdentityKeyField(row.from);
        return {
          ...row,
          item: item ?? undefined,
          status,
          ...(pendingId ? { pendingId } : {}),
          ...(failureReason ? { failureReason } : { failureReason: undefined }),
          ...(retry ? { retry } : { retry: undefined }),
          ...(archivedAt ? { archivedAt } : { archivedAt: undefined }),
          ...(from ? { from } : { from: undefined }),
        };
      })
      .filter((row) => !isLooseImportArrival(row));
    parsedRaw = raw;
    parsedJobGeneration = jobIndexGeneration();
    parsedEntries = entries;
    return entries;
  } catch {
    return [];
  }
}

/**
 * A per-card arrival row written for an import leg outside its job. The job's
 * folded record and the ledger tell that transaction; at thousands of items
 * these rows pushed every older record out of the store, and the ones written
 * as Verifying… never settled.
 */
function isLooseImportArrival(row: ActivityEntry): boolean {
  return (
    row.kind === "earned" &&
    !row.sendGroupId &&
    activityRowIsItem(row) &&
    jobOfTxid(row.txid) != null
  );
}

function normalizeActivityRetry(value: unknown): ActivityRetry | undefined {
  if (!value || typeof value !== "object") return undefined;
  const row = value as Record<string, unknown>;
  const toAddress =
    typeof row.toAddress === "string" ? row.toAddress.trim() : "";
  if (!toAddress) return undefined;
  const recipientIdentityKey =
    typeof row.recipientIdentityKey === "string" &&
    row.recipientIdentityKey.trim()
      ? row.recipientIdentityKey.trim()
      : undefined;
  const friendLabel =
    typeof row.friendLabel === "string" && row.friendLabel.trim()
      ? row.friendLabel.trim().slice(0, 80)
      : undefined;
  if (row.kind === "send-collectable") {
    const outpoint =
      typeof row.outpoint === "string" ? row.outpoint.trim() : "";
    if (!outpoint) return undefined;
    return {
      kind: "send-collectable",
      outpoint,
      toAddress,
      ...(recipientIdentityKey ? { recipientIdentityKey } : {}),
      ...(friendLabel ? { friendLabel } : {}),
    };
  }
  if (row.kind === "send-bsv") {
    const satoshis =
      typeof row.satoshis === "number" && Number.isFinite(row.satoshis)
        ? Math.trunc(row.satoshis)
        : 0;
    if (satoshis <= 0) return undefined;
    return {
      kind: "send-bsv",
      toAddress,
      satoshis,
      ...(recipientIdentityKey ? { recipientIdentityKey } : {}),
      ...(friendLabel ? { friendLabel } : {}),
    };
  }
  return undefined;
}

/** Bumps on every write — activity feed caches must not serve a pre-write snapshot. */
let writeGeneration = 0;

subscribeActivityLedger(() => {
  writeGeneration += 1;
  for (const cb of listeners) cb();
});

/** Monotonic generation for feed cache invalidation (remount-safe). */

/** Drop parse cache and notify so Activity reloads the active account store. */
export function rebindAppActivityForAccount(): void {
  parsedRaw = null;
  parsedEntries = [];
  writeGeneration += 1;
  for (const cb of listeners) cb();
}

export function getActivityWriteGeneration(): number {
  return writeGeneration;
}

/**
 * Trace money rows in and out of storage.
 *
 * Activity writes were silent, so "the balance moved but no row appeared" could
 * not be told apart from "a row was written and never drawn" without a
 * screenshot and a guess. Events are omitted — they are frequent and never the
 * thing in question.
 */
function logActivityWrite(
  outcome: "new" | "merged" | "skipped",
  row: { kind: ActivityKind; method: string; sats: number; txid?: string },
  detail: string
): void {
  if (row.kind === "event") return;
  const id = row.txid ? `${row.txid.slice(0, 12)}…` : "no-txid";
  console.info(
    `[activity] ${outcome} ${row.kind}/${row.method} ${row.sats} sat ${id} — ${detail}`
  );
}

function ownerIsCurrent(owner?: BoundAccountKeyScope): boolean {
  if (!owner) return true;
  const current = peekAccountLocalKeyScope();
  return (
    current.accountIndex === owner.accountIndex &&
    current.identityKey === owner.identityKey &&
    current.chain === owner.chain
  );
}

function announceSettledSpend(
  entry: ActivityEntry,
  owner?: BoundAccountKeyScope
): void {
  if (
    !ownerIsCurrent(owner) ||
    entry.kind !== "spent" ||
    entry.status === "pending" ||
    entry.status === "failed" ||
    !entry.txid
  ) {
    return;
  }
  announceSpendCompleted({
    txid: entry.txid,
    sats: entry.sats,
    method: entry.method,
    note: entry.note,
    item: entry.item,
  });
}

/**
 * Activity is a projection, not the custody ledger. Keep enough recent history
 * for the feed without letting rich item metadata consume a WebView's entire
 * 5MB origin quota. Full wallet history remains in Toolbox/BRC-39.
 */
export const ACTIVITY_DURABLE_MAX_BYTES = 512 * 1024;
const ACTIVITY_DURABLE_MAX_ROWS = 1000;

const encodeActivity = (rows: ActivityEntry[]) =>
  JSON.stringify({ v: storageRegistry.activity.version, data: rows });

const activityFits = (rows: ActivityEntry[], body: string) =>
  rows.length <= ACTIVITY_DURABLE_MAX_ROWS &&
  body.length <= ACTIVITY_DURABLE_MAX_BYTES;

const normalOutpoint = (value: string | undefined): string | null =>
  value?.trim().toLowerCase().replace("_", ".") || null;

type LedgerIndex = {
  /** A coin-only transaction's single net-effect row. */
  money: ReadonlyMap<string, ActivityEntry>;
  /** Item legs by transaction, keyed by the outpoint each one moved. */
  items: ReadonlyMap<string, ReadonlyMap<string, ActivityEntry>>;
};

let ledgerIndexCache: {
  ledger: readonly ActivityEntry[];
  index: LedgerIndex;
} | null = null;

function ledgerIndexOf(ledger: readonly ActivityEntry[]): LedgerIndex {
  if (ledgerIndexCache?.ledger === ledger) return ledgerIndexCache.index;
  const money = new Map<string, ActivityEntry>();
  const items = new Map<string, Map<string, ActivityEntry>>();
  for (const row of ledger) {
    const outpoint = normalOutpoint(row.item?.outpoint);
    if (!outpoint) {
      money.set(row.txid!, row);
      continue;
    }
    const legs = items.get(row.txid!) ?? new Map<string, ActivityEntry>();
    legs.set(outpoint, row);
    items.set(row.txid!, legs);
  }
  const index = { money, items };
  ledgerIndexCache = { ledger, index };
  return index;
}

/**
 * Which ledger rows the stored rows already tell.
 *
 * One transaction can be several activities — a send to yourself, a purchase
 * from yourself, a batch — so coverage is per activity, not per txid. An item
 * leg is covered by the stored row for that outpoint; a stored item row whose
 * outpoint the ledger does not know covers that direction's legs rather than
 * doubling them. A coin-only transaction's net row is covered by any stored
 * row: the stored rows carry what the net hides.
 */
function storedLedgerCoverage(
  stored: readonly ActivityEntry[],
  index: LedgerIndex
): {
  covers: (row: ActivityEntry) => boolean;
  rowsByTxid: ReadonlyMap<string, number>;
  unmatchedItemKinds: ReadonlySet<string>;
} {
  const txids = new Map<string, number>();
  const outpoints = new Set<string>();
  const unmatchedItemKinds = new Set<string>();
  for (const entry of stored) {
    const txid = entry.txid?.toLowerCase();
    if (!txid) continue;
    txids.set(txid, (txids.get(txid) ?? 0) + 1);
    if (!activityRowIsItem(entry)) continue;
    const outpoint = normalOutpoint(entry.item?.outpoint);
    if (outpoint && index.items.get(txid)?.has(outpoint)) {
      outpoints.add(`${txid}:${outpoint}`);
    } else {
      unmatchedItemKinds.add(`${txid}:${entry.kind}`);
    }
  }
  return {
    covers: (row) => {
      const outpoint = normalOutpoint(row.item?.outpoint);
      if (!outpoint) return txids.has(row.txid!);
      return (
        outpoints.has(`${row.txid}:${outpoint}`) ||
        unmatchedItemKinds.has(`${row.txid}:${row.kind}`)
      );
    },
    rowsByTxid: txids,
    unmatchedItemKinds,
  };
}

/**
 * Settled rows the ledger shows by itself once they leave the store, cheapest
 * to lose first: plain wallet rows before ones carrying an app or item
 * annotation, oldest first. The ledger must tell that exact activity — a send
 * to yourself nets to the fee, so neither leg qualifies. An archived row is a
 * tombstone hiding its ledger row, so it never qualifies either.
 */
function ledgerReproducibleOrder(
  entries: ActivityEntry[],
  ledgerIsOwners: boolean
): ActivityEntry[] {
  if (!ledgerIsOwners) return [];
  const ledger = ledgerActivitySnapshot();
  if (ledger.length === 0) return [];
  const index = ledgerIndexOf(ledger);
  const { rowsByTxid, unmatchedItemKinds } = storedLedgerCoverage(
    entries,
    index
  );
  const reproduces = (entry: ActivityEntry, txid: string): boolean => {
    if (activityRowIsItem(entry)) {
      const outpoint = normalOutpoint(entry.item?.outpoint);
      const leg = outpoint ? index.items.get(txid)?.get(outpoint) : undefined;
      return (
        leg?.kind === entry.kind &&
        !unmatchedItemKinds.has(`${txid}:${entry.kind}`)
      );
    }
    const net = index.money.get(txid);
    return (
      rowsByTxid.get(txid) === 1 &&
      net?.kind === entry.kind &&
      net.sats === entry.sats
    );
  };
  // An imported item leg names its source outpoint, which no ledger leg has,
  // so it never matched above and outlived real history. The ledger still
  // holds its migrate's legs and folds them under the same job.
  const importedLeg = (entry: ActivityEntry, txid: string): boolean =>
    entry.note === IMPORTED_COLLECTABLE_NOTE &&
    !!entry.sendGroupId?.startsWith(JOB_GROUP_PREFIX) &&
    jobOfTxid(txid) === entry.sendGroupId &&
    (index.items.get(txid)?.size ?? 0) > 0;
  const imported: ActivityEntry[] = [];
  const plain: ActivityEntry[] = [];
  const annotated: ActivityEntry[] = [];
  for (const entry of entries) {
    const txid = entry.txid?.toLowerCase();
    if (!txid || entry.status || isArchivedActivity(entry) || entry.retry) {
      continue;
    }
    if (importedLeg(entry, txid)) {
      imported.push(entry);
      continue;
    }
    if (!reproduces(entry, txid)) continue;
    const bare =
      entry.origin === WALLET_ACTIVITY_ORIGIN && !entry.item && !entry.burn;
    (bare ? plain : annotated).push(entry);
  }
  const byAge = (a: ActivityEntry, b: ActivityEntry) => a.at - b.at;
  return [
    ...imported.sort(byAge),
    ...plain.sort(byAge),
    ...annotated.sort(byAge),
  ];
}

function activityBodyWithinBudget(
  entries: ActivityEntry[],
  ledgerIsOwners: boolean
): {
  body: string;
  kept: ActivityEntry[];
  shed: number;
} {
  let body = encodeActivity(entries);
  if (activityFits(entries, body)) return { body, kept: entries, shed: 0 };

  // Rows the ledger reproduces leave the store without leaving the feed. Find
  // the fewest of them to shed.
  const order = ledgerReproducibleOrder(entries, ledgerIsOwners);
  const without = (count: number) => {
    const gone = new Set(order.slice(0, count));
    return entries.filter((entry) => !gone.has(entry));
  };
  let candidates = entries;
  let shed = 0;
  if (order.length > 0) {
    const all = without(order.length);
    const allBody = encodeActivity(all);
    if (activityFits(all, allBody)) {
      let low = 1;
      let high = order.length;
      let best = all;
      let bestBody = allBody;
      let bestCount = order.length;
      while (low <= high) {
        const count = Math.floor((low + high) / 2);
        const rows = without(count);
        const encoded = encodeActivity(rows);
        if (activityFits(rows, encoded)) {
          best = rows;
          bestBody = encoded;
          bestCount = count;
          high = count - 1;
        } else {
          low = count + 1;
        }
      }
      return { body: bestBody, kept: best, shed: bestCount };
    }
    candidates = all;
    shed = order.length;
  }

  candidates = candidates.slice(-ACTIVITY_DURABLE_MAX_ROWS);
  body = encodeActivity(candidates);
  if (body.length <= ACTIVITY_DURABLE_MAX_BYTES) {
    return { body, kept: candidates, shed };
  }

  // Find the largest newest suffix that fits. Repeatedly halving after a quota
  // exception discarded far more history than necessary and only ran once the
  // whole origin was already full.
  let low = 1;
  let high = candidates.length;
  let best = candidates.slice(-1);
  let bestBody = encodeActivity(best);
  while (low <= high) {
    const count = Math.floor((low + high) / 2);
    const rows = candidates.slice(-count);
    const encoded = encodeActivity(rows);
    if (encoded.length <= ACTIVITY_DURABLE_MAX_BYTES) {
      best = rows;
      bestBody = encoded;
      low = count + 1;
    } else {
      high = count - 1;
    }
  }
  return { body: bestBody, kept: best, shed };
}

/**
 * Item art is resolved at render from the art store, the held item, or its
 * content URL. An inlined `data:` picture is a second copy of bytes that
 * already live elsewhere, and 19 of them filled the whole budget and shed
 * every older row; a `blob:` URL is dead after reload.
 */
function storableActivityRow(entry: ActivityEntry): ActivityEntry {
  const url = entry.item?.imageUrl;
  if (!url || !/^(data|blob):/i.test(url)) return entry;
  const { imageUrl: _inlined, ...item } = entry.item!;
  return { ...entry, item };
}

function writeAll(
  entries: ActivityEntry[],
  owner?: BoundAccountKeyScope,
): void {
  if (batchDepth === 0) {
    writeDurable(entries, owner);
    return;
  }
  const key = activityStorageKey(owner);
  if (batched && batched.key !== key) flushBatchedActivity();
  batched = { key, entries, owner };
}

function writeDurable(
  entries: ActivityEntry[],
  owner?: BoundAccountKeyScope,
): void {
  const current = ownerIsCurrent(owner);
  const trimmed = entries.map(storableActivityRow);
  if (current) writeGeneration += 1;
  const key = activityStorageKey(owner);
  // A refused write was silent, and the refusal drops the cached value — so on
  // a full device the row was simply gone at the next read. A payment that had
  // really happened left no trace, and a Sending… row marked failed reverted to
  // pending forever. Shed what the ledger still shows first, then the oldest:
  // losing the newest row is what makes the feed look broken.
  const { body, kept, shed } = activityBodyWithinBudget(trimmed, current);
  if (durableSetItem(key, body)) {
    if (unsaved?.key === key) unsaved = null;
    if (shed > 0) {
      console.info(
        `[activity] shed ${shed} settled row(s) to fit durable storage — wallet history still shows them`
      );
    }
    const lost = trimmed.length - kept.length - shed;
    if (lost > 0) {
      console.warn(
        `[activity] dropped ${lost} oldest row(s) to fit durable storage`
      );
    }
  } else {
    // Never trade stored history for room: a shorter write lands only by
    // deleting rows the user already saw.
    unsaved = { key, entries: kept };
    console.error(
      `[activity] durable write refused — storage is full; ${kept.length} row(s) held for this session, stored history left intact`
    );
  }
  if (current) {
    for (const cb of listeners) cb();
    scheduleActivityLedgerRefresh();
  }
}

function activityRowIsItem(row: {
  item?: ActivityItem;
  method: string;
}): boolean {
  return (
    Boolean(row.item) || /collectable|token|1sat|ordinal/i.test(row.method)
  );
}

/** True if we already logged this on-chain (or local) txid. */
export function hasActivityTxid(
  txid: string | undefined | null,
  kind?: ActivityKind,
  owner?: BoundAccountKeyScope
): boolean {
  const key = txid?.trim().toLowerCase();
  if (!key) return false;
  return readAll(owner).some(
    (e) => e.txid?.toLowerCase() === key && (kind == null || e.kind === kind)
  );
}

/** True when a receive/send for this txid has finished ingest (not just verifying). */
export function hasSettledActivityTxid(
  txid: string | undefined | null,
  kind?: ActivityKind,
  opts?: { item?: boolean }
): boolean {
  const key = txid?.trim().toLowerCase();
  if (!key) return false;
  return readAll().some((e) => {
    if (e.txid?.toLowerCase() !== key) return false;
    if (kind != null && e.kind !== kind) return false;
    if (e.status === "pending" || e.status === "failed") return false;
    if (opts?.item != null && activityRowIsItem(e) !== opts.item) return false;
    return true;
  });
}

export function isPendingActivity(entry: ActivityEntry): boolean {
  return entry.status === "pending";
}

export function isFailedActivity(entry: ActivityEntry): boolean {
  return entry.status === "failed";
}

/**
 * A signed cheque later marked failed (timeout, explorer 404) is still the
 * spend. Restoring it to settled hides the bulk Rebroadcast/Clear chrome.
 */
export function reviveFailedOutboundByTxid(txid: string): boolean {
  const id = txid.trim().toLowerCase();
  if (!/^[0-9a-f]{64}$/.test(id)) return false;
  const prev = readAll();
  let changed = false;
  const entries = prev.map((e) => {
    if (e.kind !== "spent" || e.status !== "failed") return e;
    if (e.txid?.trim().toLowerCase() !== id) return e;
    changed = true;
    const note = e.note?.replace(/^Failed:\s*/i, "").trim();
    return {
      ...e,
      status: undefined,
      failureReason: undefined,
      note: note || e.note,
    };
  });
  if (changed) writeAll(entries);
  return changed;
}

/** Short label for a failed Activity row. Long why stays in details storage. */
export function compactFailureLabel(reason: unknown): string {
  const raw = errorText(reason).replace(/\s+/g, " ").trim();
  if (!raw || raw === "[object Object]") return "Send failed";
  if (
    /already spent|doublespend|double spend|missing.?input|mempool-conflict|competing/i.test(
      raw
    )
  ) {
    return "Already spent";
  }
  if (
    /timed? ?out|never confirmed|stopped hearing|signing took too long/i.test(
      raw
    )
  ) {
    return "Send timed out";
  }
  if (
    /unreachable|no network|connection|service error|fetch failed/i.test(raw)
  ) {
    return "No network";
  }
  if (/not iterable|locking script|missing script/i.test(raw))
    return "Missing script";
  if (/broadcast failed|not accepted|rejected|not sent/i.test(raw))
    return "Not sent";
  const first = raw.split(/[.(—–]/)[0]!.trim();
  return first.length > 28 ? `${first.slice(0, 27)}…` : first || "Send failed";
}

/** Reason stored on a failed row — never blank once a row is failed. */
export function activityFailureReason(entry: ActivityEntry): string | null {
  if (entry.status !== "failed") return null;
  return entry.failureReason?.trim() || "Send failed";
}

/** Compact subtitle for the Activity feed. */
export function activityFailureLabel(entry: ActivityEntry): string | null {
  if (entry.status !== "failed") return null;
  return compactFailureLabel(entry.failureReason);
}

/** True if we already logged a collectable receive/send for this tip outpoint. */
export function hasActivityItemOutpoint(
  outpoint: string | undefined | null
): boolean {
  const key = outpoint?.trim().toLowerCase().replace("_", ".");
  if (!key) return false;
  return readAll().some((e) => {
    const op = e.item?.outpoint?.trim().toLowerCase().replace("_", ".");
    return op === key;
  });
}

/** True when this tip outpoint already has a settled activity row. */
export function hasSettledActivityItemOutpoint(
  outpoint: string | undefined | null,
  owner?: BoundAccountKeyScope
): boolean {
  const key = outpoint?.trim().toLowerCase().replace("_", ".");
  if (!key) return false;
  return readAll(owner).some((e) => {
    const op = e.item?.outpoint?.trim().toLowerCase().replace("_", ".");
    return op === key && e.status !== "pending";
  });
}

export function subscribeAppActivity(cb: ActivityListener): () => void {
  listeners.add(cb);
  return () => {
    listeners.delete(cb);
  };
}

function findActivityMatchIndex(
  entries: ActivityEntry[],
  args: {
    kind: ActivityKind;
    txid?: string;
    item?: ActivityItem;
    method: string;
    pendingId?: string;
  }
): number {
  const pendingId = args.pendingId?.trim();
  if (pendingId) {
    const byPending = entries.findIndex(
      (e) => e.pendingId === pendingId && e.kind === args.kind
    );
    if (byPending >= 0) return byPending;
    // New pendingId must not collapse onto a prior settled spend of the same tip
    // (failed broadcast / chain-ingest restore). Only refresh an in-flight pending
    // row for this outpoint; otherwise insert a fresh Sending… row.
    const outpoint = args.item?.outpoint
      ?.trim()
      .toLowerCase()
      .replace("_", ".");
    if (outpoint) {
      const byPendingOp = entries.findIndex((e) => {
        if (e.kind !== args.kind || e.status !== "pending") return false;
        const op = e.item?.outpoint?.trim().toLowerCase().replace("_", ".");
        return op === outpoint;
      });
      if (byPendingOp >= 0) return byPendingOp;
    }
    // The pending row is gone (swept as a placeholder, or the send began on
    // another device) but the transaction may already have its settled row —
    // an app "Paid" row or a replica merge. Returning -1 here wrote a second
    // spent row for the same txid; two records then shared one feed key and
    // React kept stale rows on screen. A txid names the transaction exactly,
    // so fall through to the txid match. Without a txid there is nothing to
    // match on and a fresh Sending… row is right.
    if (!args.txid?.trim()) return -1;
    return findActivityTxMatchIndex(entries, args);
  }
  const outpoint = args.item?.outpoint?.trim().toLowerCase().replace("_", ".");
  if (outpoint) {
    const byOp = entries.findIndex((e) => {
      const op = e.item?.outpoint?.trim().toLowerCase().replace("_", ".");
      return op === outpoint && e.kind === args.kind;
    });
    if (byOp >= 0) return byOp;
  }
  const packOrigin = args.item?.origin?.trim().toLowerCase();
  if (
    args.kind === "event" &&
    packOrigin &&
    (args.method === "index-install" || args.method === "index-sync")
  ) {
    const byPack = entries.findIndex(
      (e) =>
        e.kind === "event" &&
        e.status === "pending" &&
        e.item?.origin?.trim().toLowerCase() === packOrigin &&
        (e.method === "index-install" || e.method === "index-sync")
    );
    if (byPack >= 0) return byPack;
  }
  return findActivityTxMatchIndex(entries, args);
}

/** The row for this transaction and direction — item rows by their own tip. */
function findActivityTxMatchIndex(
  entries: ActivityEntry[],
  args: { kind: ActivityKind; txid?: string; item?: ActivityItem; method: string }
): number {
  const txid = args.txid?.trim().toLowerCase();
  if (!txid) return -1;
  const outpoint = args.item?.outpoint?.trim().toLowerCase().replace("_", ".");
  const wantItem = activityRowIsItem(args);
  return entries.findIndex((e) => {
    if (e.kind !== args.kind) return false;
    if (e.txid?.toLowerCase() !== txid) return false;
    if (activityRowIsItem(e) !== wantItem) return false;
    // Batch self-sends put multiple collectables in one tx. Never collapse a
    // different tip onto an existing item row just because the txid matches.
    if (wantItem && outpoint) {
      const existingOp = e.item?.outpoint
        ?.trim()
        .toLowerCase()
        .replace("_", ".");
      if (existingOp && existingOp !== outpoint) return false;
    }
    // BNT rows carry no outpoint; two different assets on one txid are distinct
    // rows. A pending placeholder origin (`${txid}_pending`) names no asset yet.
    if (wantItem) {
      const assetKey = (item?: ActivityItem): string | undefined => {
        const id = (item?.tokenId ?? item?.origin)?.trim().toLowerCase();
        return id && !id.endsWith("_pending") ? id : undefined;
      };
      const a = assetKey(args.item);
      const b = assetKey(e.item);
      if (a && b && a !== b) return false;
    }
    return true;
  });
}

export function recordAppActivity(args: {
  origin: string | undefined;
  kind: ActivityKind;
  sats: number;
  method: string;
  note?: string;
  txid?: string;
  item?: ActivityItem;
  status?: ActivityStatus;
  failureReason?: string;
  pendingId?: string;
  sendGroupId?: string;
  from?: string;
}): void {
  upsertAppActivity(args);
}

/**
 * Insert or update a money/item row. Same txid + kind + (item vs BSV) collapses
 * so a verifying receive becomes the settled row instead of a duplicate.
 * Distinct collectable outpoints on the same tx keep separate rows.
 */
export function upsertAppActivity(args: {
  origin: string | undefined;
  kind: ActivityKind;
  sats: number;
  method: string;
  note?: string;
  txid?: string;
  item?: ActivityItem;
  status?: ActivityStatus;
  pendingId?: string;
  sendGroupId?: string;
  failureReason?: string;
  retry?: ActivityRetry;
  burn?: ActivityBurn;
  from?: string;
}, owner?: BoundAccountKeyScope): void {
  const sats = Math.max(0, Math.trunc(args.sats));
  const from = normalizeIdentityKeyField(args.from);
  const item = normalizeActivityItem(args.item);
  const isEvent = args.kind === "event";
  const pending = args.status === "pending";
  const failed = args.status === "failed";
  // Item transfers are meaningful even when the tip is only 1 satoshi — never drop them
  // because the money amount is dust. Events (connect, friend, …) may be zero-sats.
  // Pending BSV receives may not know sats yet — still show Verifying… in Activity.
  // Pending outbound sends (sats > 0 or item) must show before a txid exists.
  // A failed send must survive even with no amount — it is the only trace left.
  if (sats <= 0 && !item && !isEvent && !pending && !failed) {
    logActivityWrite(
      "skipped",
      { kind: args.kind, method: args.method, sats, txid: args.txid },
      "no amount, item, or status"
    );
    return;
  }
  if (isEvent && !(args.note?.trim() || args.method.trim())) return;
  const origin = normalizeAppHost(args.origin);
  const txid = args.txid?.trim() || undefined;
  const pendingId = args.pendingId?.trim() || undefined;
  const sendGroupId = args.sendGroupId?.trim() || undefined;
  // The first pending row written during the wallet's own spend is that spend's
  // row: the live action takes the row's id so every surface joins them exactly.
  if (pending && pendingId && !owner) {
    const live = walletAction();
    if (live && live.id.startsWith("wallet:")) adoptWalletActionId(pendingId);
  }
  // The row learning its txid is the action learning it: from here the row
  // projects the transaction, not the phases the wallet still walks after it.
  if (txid && pendingId && !owner && /^[0-9a-f]{64}$/i.test(txid)) {
    liveAction(pendingId)?.txid(txid);
  }
  const entries = [...readAll(owner)];
  const idx = findActivityMatchIndex(entries, {
    kind: args.kind,
    txid,
    item: item ?? args.item,
    method: args.method,
    pendingId,
  });
  if (idx >= 0) {
    const prev = entries[idx]!;
    // A settled receive is history. Replays (cache re-entry, inbox re-delivery,
    // ingest retries) re-announce it; none may rewrite it to "Receiving …".
    const settledReceive =
      args.kind === "earned" && prev.status !== "pending" && prev.status !== "failed";
    // Only a real name may replace the placeholder a receive settled with.
    const placeholder = (name: string | undefined) =>
      !name?.trim() || name.trim() === "Collectable" || name.trim() === "Token";
    const keepSettled =
      settledReceive && !(placeholder(prev.item?.name) && !placeholder(item?.name));
    if (settledReceive && pending) {
      if (from && !prev.from) {
        entries[idx] = { ...prev, from };
        writeAll(entries, owner);
        return;
      }
      logActivityWrite(
        "skipped",
        { kind: args.kind, method: args.method, sats, txid },
        "settled receive kept"
      );
      return;
    }
    // Never take a settled row back to verifying.
    const nextStatus =
      prev.status !== "pending" && pending
        ? prev.status
        : args.status === "complete"
        ? undefined
        : args.status ?? prev.status;
    const prevIsToken =
      Boolean(prev.item?.tokenId?.trim()) ||
      prev.method === "receive-token" ||
      prev.method === "send-token" ||
      prev.method === "mint-token";
    // Ingest sees a mint's outputs land in the wallet and announces them as a
    // receive on the same txid; the mint row keeps its method and note.
    const preserveCollectableMint =
      (prev.method === "mint-collectable" &&
        args.method === "receive-collectable") ||
      (prev.method === "mint-token" &&
        (args.method === "receive-token" ||
          args.method === "receive-collectable"));
    const nextItem =
      prevIsToken && args.method === "receive-collectable"
        ? prev.item
        : item
        ? prev.item
          ? keepSettled
            ? { ...item, ...prev.item }
            : { ...prev.item, ...item }
          : item
        : prev.item;
    const nextMethod =
      (prevIsToken && args.method === "receive-collectable") ||
      preserveCollectableMint
        ? prev.method
        : args.method || prev.method;
    const nextPendingId = pendingId || prev.pendingId;
    // A confirmed txid clears an earlier failure; otherwise keep the reason.
    const nextFailureReason =
      nextStatus === "failed"
        ? normalizeFailureReason(args.failureReason) ?? prev.failureReason
        : undefined;
    const nextRetry = normalizeActivityRetry(args.retry) ?? prev.retry;
    entries[idx] = {
      ...prev,
      origin: origin || prev.origin,
      sats: isEvent ? 0 : sats > 0 ? sats : prev.sats,
      method: nextMethod,
      note:
        preserveCollectableMint || (keepSettled && prev.note)
          ? prev.note
          : args.note ?? prev.note,
      txid: txid || prev.txid,
      ...(nextItem ? { item: nextItem } : {}),
      ...(nextStatus === "pending" || nextStatus === "failed"
        ? { status: nextStatus }
        : { status: undefined }),
      ...(nextPendingId
        ? { pendingId: nextPendingId }
        : { pendingId: undefined }),
      ...(sendGroupId || prev.sendGroupId
        ? { sendGroupId: sendGroupId || prev.sendGroupId }
        : {}),
      ...(nextFailureReason
        ? { failureReason: nextFailureReason }
        : { failureReason: undefined }),
      ...(nextRetry ? { retry: nextRetry } : { retry: undefined }),
      ...(args.burn || prev.burn ? { burn: args.burn ?? prev.burn } : {}),
      ...(from || prev.from ? { from: prev.from ?? from } : {}),
    };
    // Inbox replays and ingest retries re-announce the same row every few
    // seconds; each write re-serializes the whole store.
    if (sameActivityRow(prev, entries[idx]!)) {
      announceSettledSpend(prev, owner);
      return;
    }
    // A merge keeps the matched row's `at`, so it stays where it was in the
    // feed rather than appearing as something that just happened.
    logActivityWrite(
      "merged",
      { kind: args.kind, method: args.method, sats, txid },
      `into row ${idx + 1} of ${entries.length}, first seen ${new Date(
        prev.at
      ).toISOString()}`
    );
    writeAll(entries, owner);
    announceSettledSpend(entries[idx]!, owner);
    return;
  }
  logActivityWrite(
    "new",
    { kind: args.kind, method: args.method, sats, txid },
    `${entries.length + 1} row(s) held`
  );
  const next: ActivityEntry = {
    id: `${Date.now()}-${Math.random().toString(16).slice(2, 8)}`,
    origin,
    kind: args.kind,
    sats: isEvent ? 0 : sats,
    // A late annotation on a transaction the feed already shows from the
    // ledger stays where it was rather than jumping to the top.
    at: (ownerIsCurrent(owner) ? ledgerTimeOfTxid(txid) : null) ?? Date.now(),
    method: args.method,
    note: args.note,
    txid,
    ...(item ? { item } : {}),
    ...(pending ? { status: "pending" as const } : {}),
    ...(failed ? { status: "failed" as const } : {}),
    ...(failed
      ? { failureReason: normalizeFailureReason(args.failureReason) }
      : {}),
    ...((pending || failed) && pendingId ? { pendingId } : {}),
    ...(sendGroupId ? { sendGroupId } : {}),
    ...(from ? { from } : {}),
    ...(normalizeActivityRetry(args.retry)
      ? { retry: normalizeActivityRetry(args.retry) }
      : {}),
    ...(args.burn ? { burn: args.burn } : {}),
  };
  writeAll([...entries, next], owner);
  announceSettledSpend(next, owner);
}

/** Activity row as soon as a peer tip/pay lands — before internalize finishes. */
export function noteInboundReceivePending(args: {
  txid: string;
  /** Sender's wallet identity key, when the receive came through its inbox. */
  from?: string;
  sats?: number;
  item?: boolean;
  itemName?: string;
  itemOrigin?: string;
  outpoint?: string;
}, owner?: BoundAccountKeyScope): void {
  const txid = args.txid.trim().toLowerCase();
  if (!/^[0-9a-f]{64}$/.test(txid)) return;
  if (isGhostTxSuppressed(txid)) return;
  if (args.item) {
    const name = args.itemName?.trim() || "Collectable";
    const outpoint = args.outpoint?.trim() || undefined;
    // Never invent `${txid}.0` — batch receives tip at other vouts, and a fake
    // .0 orphans Verifying… or collapses two foxes onto one activity row.
    const origin =
      args.itemOrigin?.trim() ||
      (outpoint ? outpoint.replace(/\.(\d+)$/, "_$1") : undefined) ||
      `${txid}_pending`;
    upsertAppActivity({
      origin: WALLET_ACTIVITY_ORIGIN,
      from: args.from,
      kind: "earned",
      sats: 1,
      method: "receive-collectable",
      note: `Receiving ${name}`,
      txid,
      status: "pending",
      item: {
        name,
        origin,
        ...(outpoint ? { outpoint } : {}),
      },
    }, owner);
    return;
  }
  upsertAppActivity({
    origin: WALLET_ACTIVITY_ORIGIN,
    from: args.from,
    kind: "earned",
    sats: Math.max(0, Math.trunc(args.sats ?? 0)),
    method: "receive",
    note: "Received coins",
    txid,
    status: "pending",
  }, owner);
}

/** Mark a verifying receive as settled (or create the row if ingest skipped pending). */
export function noteInboundReceiveComplete(args: {
  txid: string;
  /** Sender's wallet identity key, when the receive came through its inbox. */
  from?: string;
  sats?: number;
  item?: boolean;
  itemName?: string;
  itemOrigin?: string;
  outpoint?: string;
  token?: {
    tokenId: string;
    amount: string;
    sym: string;
    dec: number;
    icon?: string;
  };
}, owner?: BoundAccountKeyScope): void {
  const txid = args.txid.trim().toLowerCase();
  if (!/^[0-9a-f]{64}$/.test(txid)) return;
  if (args.item) {
    const name =
      args.token?.sym?.trim() || args.itemName?.trim() || "Collectable";
    const outpoint = args.outpoint?.trim() || undefined;
    const origin =
      args.token?.tokenId?.trim() ||
      args.itemOrigin?.trim() ||
      (outpoint ? outpoint.replace(/\.(\d+)$/, "_$1") : undefined) ||
      `${txid}_pending`;
    upsertAppActivity({
      origin: WALLET_ACTIVITY_ORIGIN,
      from: args.from,
      kind: "earned",
      sats: 1,
      method: args.token ? "receive-token" : "receive-collectable",
      note: args.token
        ? `Received ${formatActivityTokenAmt(
            args.token.amount,
            args.token.dec
          )} ${name}`
        : `Received ${name}`,
      txid,
      status: "complete",
      item: {
        name,
        origin,
        ...(outpoint ? { outpoint } : {}),
        ...(args.token
          ? {
              tokenId: args.token.tokenId,
              amt: args.token.amount,
              dec: args.token.dec,
              ...(args.token.icon ? { icon: args.token.icon } : {}),
            }
          : {}),
      },
    }, owner);
    return;
  }
  upsertAppActivity({
    origin: WALLET_ACTIVITY_ORIGIN,
    from: args.from,
    kind: "earned",
    sats: Math.max(0, Math.trunc(args.sats ?? 0)),
    method: "receive",
    note: "Received coins",
    txid,
    status: "complete",
  }, owner);
}

/** Activity row the moment an outbound send starts — survives Back / navigate away. */
export function noteOutboundSendPending(args: {
  pendingId: string;
  sats: number;
  to: string;
  friendLabel?: string | null;
  recipientIdentityKey?: string | null;
  item?: ActivityItem;
  /** Shared by every leg of one multi-item transfer, so Activity folds it now. */
  sendGroupId?: string;
}): void {
  const pendingId = args.pendingId.trim();
  if (!pendingId) return;
  const sendGroupId = args.sendGroupId?.trim() || undefined;
  const recipient = formatActivityRecipientDisplay({
    friendLabel: args.friendLabel,
    to: args.to,
  });
  if (args.item) {
    const isToken = Boolean(args.item.tokenId);
    const name = args.item.name?.trim() || (isToken ? "Token" : "Collectable");
    const qty =
      isToken && args.item.amt
        ? formatActivityTokenAmt(args.item.amt, args.item.dec ?? 0)
        : null;
    upsertAppActivity({
      origin: WALLET_ACTIVITY_ORIGIN,
      kind: "spent",
      sats: Math.max(1, Math.trunc(args.sats) || 1),
      method: isToken ? "send-token" : "send-collectable",
      note: qty
        ? `Sending ${qty} ${name} to ${recipient}`
        : `Sending ${name} to ${recipient}`,
      status: "pending",
      pendingId,
      ...(sendGroupId ? { sendGroupId } : {}),
      item: args.item,
      ...(isToken
        ? {}
        : {
            retry: {
              kind: "send-collectable",
              outpoint: args.item.outpoint ?? "",
              toAddress: args.to,
              ...(args.recipientIdentityKey
                ? { recipientIdentityKey: args.recipientIdentityKey }
                : {}),
              ...(args.friendLabel ? { friendLabel: args.friendLabel } : {}),
            },
          }),
    });
    return;
  }
  upsertAppActivity({
    origin: WALLET_ACTIVITY_ORIGIN,
    kind: "spent",
    sats: Math.max(0, Math.trunc(args.sats)),
    method: "send",
    note: `Sending to ${recipient}`,
    status: "pending",
    pendingId,
    retry: bsvRetry(args),
  });
}

function shortenActivityCounterparty(value: string): string {
  const v = value.trim();
  if (v.length <= 20) return v;
  return `${v.slice(0, 10)}…${v.slice(-8)}`;
}

/** Human-readable counterparty for Activity titles and notes. */
export function formatActivityRecipientDisplay(args: {
  friendLabel?: string | null;
  to: string;
}): string {
  const label = args.friendLabel?.trim();
  const to = args.to.trim();
  if (label) {
    const normalized = label.toLowerCase() === "me" ? "myself" : label;
    // Identity keys and long addresses belong in detail rows, not parenthesized.
    if (/^[0-9a-f]{64}$/i.test(to) || to.length >= 34) return normalized;
    if (to.length <= 20) return `${normalized} (${to})`;
    return normalized;
  }
  return shortenActivityCounterparty(to);
}

/** Counterparty name for wallet payment rows — never the full identity key. */
export function activityRecipientLabel(entry: ActivityEntry): string | null {
  const retry = entry.retry;
  if (retry && "toAddress" in retry) {
    return formatActivityRecipientDisplay({
      friendLabel: retry.friendLabel,
      to: retry.toAddress,
    });
  }
  const note = entry.note?.trim();
  if (!note) return null;
  const match =
    note.match(/^Sent(?:ing)?(?:\s+[\d,.\s]+)?(?:\s+\S+)?\s+to\s+(.+)$/i) ??
    note.match(/^Received from\s+(.+)$/i);
  if (!match) return null;
  let label = match[1]!.trim();
  const paren = label.match(/^(.+?)\s+\(([^)]+)\)$/);
  if (paren) {
    const inner = paren[2]!.trim();
    if (/^[0-9a-f]{64}$/i.test(inner) || inner.length >= 34) {
      label = paren[1]!.trim();
    }
  }
  if (label.toLowerCase() === "me") return "myself";
  return label || null;
}

/** Whether an activity row is a payment/item move with this friend. */
export function activityMatchesFriend(
  entry: ActivityEntry,
  friend: { identityKey: string; label: string }
): boolean {
  if (entry.origin !== WALLET_ACTIVITY_ORIGIN) return false;
  if (entry.kind !== "spent" && entry.kind !== "earned") return false;
  const ik = friend.identityKey.trim().toLowerCase();
  const label = friend.label.trim().toLowerCase();
  const retry = entry.retry;
  if (retry?.recipientIdentityKey?.trim().toLowerCase() === ik) return true;
  if (retry?.friendLabel?.trim().toLowerCase() === label) return true;
  const recipient = activityRecipientLabel(entry)?.trim().toLowerCase();
  return Boolean(recipient && recipient === label);
}

/** Recipient + amount a payment row needs to be retried or explained after it dies. */
function bsvRetry(args: {
  sats: number;
  to: string;
  friendLabel?: string | null;
  recipientIdentityKey?: string | null;
}): ActivityRetry | undefined {
  const satoshis = Math.max(0, Math.trunc(args.sats));
  const toAddress = args.to.trim();
  if (satoshis <= 0 || !toAddress) return undefined;
  return {
    kind: "send-bsv",
    toAddress,
    satoshis,
    ...(args.recipientIdentityKey
      ? { recipientIdentityKey: args.recipientIdentityKey }
      : {}),
    ...(args.friendLabel ? { friendLabel: args.friendLabel } : {}),
  };
}

/** Promote a Sending… row to Settled after broadcast accepts. */
export function noteOutboundSendComplete(args: {
  pendingId: string;
  txid: string;
  sats: number;
  to: string;
  friendLabel?: string | null;
  recipientIdentityKey?: string | null;
  item?: ActivityItem;
}): void {
  const pendingId = args.pendingId.trim();
  const txid = args.txid.trim().toLowerCase();
  if (!pendingId) return;
  if (!/^[0-9a-f]{64}$/.test(txid) && !txid.startsWith("local-")) return;
  const recipient = formatActivityRecipientDisplay({
    friendLabel: args.friendLabel,
    to: args.to,
  });
  if (args.item) {
    const isToken = Boolean(args.item.tokenId);
    const name = args.item.name?.trim() || (isToken ? "Token" : "Collectable");
    const qty =
      isToken && args.item.amt
        ? formatActivityTokenAmt(args.item.amt, args.item.dec ?? 0)
        : null;
    upsertAppActivity({
      origin: WALLET_ACTIVITY_ORIGIN,
      kind: "spent",
      sats: Math.max(1, Math.trunc(args.sats) || 1),
      method: isToken ? "send-token" : "send-collectable",
      note: qty
        ? `Sent ${qty} ${name} to ${recipient}`
        : `Sent ${name} to ${recipient}`,
      txid,
      status: "complete",
      pendingId,
      item: args.item,
      ...(isToken
        ? {}
        : {
            retry: {
              kind: "send-collectable",
              outpoint: args.item.outpoint ?? "",
              toAddress: args.to,
              ...(args.recipientIdentityKey
                ? { recipientIdentityKey: args.recipientIdentityKey }
                : {}),
              ...(args.friendLabel ? { friendLabel: args.friendLabel } : {}),
            },
          }),
    });
    return;
  }
  upsertAppActivity({
    origin: WALLET_ACTIVITY_ORIGIN,
    kind: "spent",
    sats: Math.max(0, Math.trunc(args.sats)),
    method: "send",
    note: `Sent to ${recipient}`,
    txid,
    status: "complete",
    pendingId,
    retry: bsvRetry(args),
  });
}

/**
 * Drop a Sending… row when the send is abandoned with nothing to report
 * (user cancel / superseded). A send that *failed* must use
 * {@link failOutboundSendPending} so Activity keeps the reason.
 */
export function clearOutboundSendPending(pendingId: string): void {
  const id = pendingId.trim();
  if (!id) return;
  const prev = readAll();
  const entries = prev.filter(
    (e) => !(e.pendingId === id && e.status === "pending" && e.kind === "spent")
  );
  if (entries.length !== prev.length) writeAll(entries);
}

/**
 * Turn a Sending… row into a terminal failed row carrying why it failed.
 * Keeps the amount, recipient and item so Activity can explain the dead send
 * instead of silently dropping it.
 */
export function failOutboundSendPending(args: {
  pendingId: string;
  reason: unknown;
}): boolean {
  const id = args.pendingId.trim();
  if (!id) return false;
  const reason = normalizeFailureReason(args.reason) ?? "Send failed";
  const prev = readAll();
  let changed = false;
  const entries = prev.map((e) => {
    if (e.pendingId !== id || e.kind !== "spent") return e;
    // A signed cheque is already the spend. Never rewrite it as failed.
    if (e.status !== "pending" || e.txid) return e;
    changed = true;
    const name = e.item?.name?.trim();
    return {
      ...e,
      status: "failed" as const,
      failureReason: reason,
      note: name ? `${name} was not sent` : "Payment was not sent",
    };
  });
  if (changed) writeAll(entries);
  return changed;
}

/**
 * Rewrite a settled outbound row when background miner submit later hard-fails
 * (e.g. missing inputs). Optimistic transport silence does not call this.
 */
export function noteOutboundSendBroadcastFailed(args: {
  pendingId?: string;
  txid?: string;
  reason: unknown;
}): boolean {
  const pendingId = args.pendingId?.trim();
  const txid = args.txid?.trim().toLowerCase();
  if (txid && txHadArcadeSubmitContact(txid)) {
    console.info(
      "[activity] broadcast failure ignored — Arcade submit still in flight",
      txid.slice(0, 12)
    );
    return false;
  }
  const reason = normalizeFailureReason(args.reason) ?? "Broadcast failed";
  if (!pendingId && !txid) return false;
  let changed = false;
  const entries = readAll().map((e) => {
    if (e.kind !== "spent") return e;
    const matchPending = Boolean(pendingId && e.pendingId === pendingId);
    const matchTxid = Boolean(txid && e.txid?.toLowerCase() === txid);
    if (!matchPending && !matchTxid) return e;
    if (e.status === "failed") return e;
    changed = true;
    const name = e.item?.name?.trim();
    return {
      ...e,
      status: "failed" as const,
      failureReason: reason,
      note: name
        ? `${name} was not sent`
        : e.note?.startsWith("Sent ")
        ? `Failed: ${e.note}`
        : "Payment was not sent",
    };
  });
  if (changed) writeAll(entries);
  return changed;
}

function normalizeActivityOutpoint(outpoint: string): string {
  return outpoint
    .trim()
    .toLowerCase()
    .replace(/_(\d+)$/, ".$1");
}

/** Pending receives still waiting on ingest. Includes rows the feed has not painted. */
export function listPendingInboundReceives(): ActivityEntry[] {
  return readAll().filter(
    (entry) =>
      entry.status === "pending" &&
      entry.kind === "earned" &&
      typeof entry.txid === "string" &&
      /^[0-9a-f]{64}$/i.test(entry.txid)
  );
}

/** Drop a Verifying… receive when ingest fails before the tip is held. */
export function clearInboundReceivePending(txid: string): void {
  const id = txid.trim().toLowerCase();
  if (!/^[0-9a-f]{64}$/.test(id)) return;
  const prev = readAll();
  const entries = prev.filter(
    (e) =>
      !(
        e.txid?.toLowerCase() === id &&
        e.status === "pending" &&
        e.kind === "earned"
      )
  );
  if (entries.length !== prev.length) writeAll(entries);
}

/** How long a Verifying… receive may wait to internalize. */
const STALE_INBOUND_MS = 120_000;

/**
 * Drop Verifying… receives older than `maxAgeMs` that never internalized.
 * Stops Activity from spinning forever after a failed soft-latch ingest.
 */
export function expireStaleInboundPending(
  maxAgeMs = STALE_INBOUND_MS,
  now = Date.now()
): number {
  const prev = readAll();
  const entries = prev.filter((e) => {
    if (e.status !== "pending" || e.kind !== "earned") return true;
    return now - e.at < maxAgeMs;
  });
  const removed = prev.length - entries.length;
  if (removed > 0) writeAll(entries);
  return removed;
}

/** Last time the stuck-row census was printed, so a busy feed says it once. */
let lastStuckReportAt = 0;
const STUCK_REPORT_INTERVAL_MS = 60_000;

/** Same window the stuck-payment watchdog uses before a Sending… row is dead. */
const STALE_OUTBOUND_MS = 90_000;

/**
 * Debris from an approval that is over, not a send in flight.
 *
 * A zero-sat, item-less, txid-less pending spend names no transaction, amount
 * or custody event — it is only the "Approving" line painted while the user is
 * still in the permission prompt. Past the watchdog window it is a phantom,
 * and it reads exactly like a live send, so a feed must never project it. That
 * has to be decided at read time: the durable cleanup pass yields while a
 * spend holds priority, and it needs a storage write that a full store
 * refuses, so neither can be a precondition for the row disappearing.
 */
export function isStaleApprovalPlaceholder(
  entry: ActivityEntry,
  now = Date.now()
): boolean {
  return (
    entry.status === "pending" &&
    entry.kind === "spent" &&
    !entry.txid &&
    !entry.item &&
    entry.sats <= 0 &&
    now - entry.at >= STALE_OUTBOUND_MS
  );
}

/**
 * Name the Sending… rows that outlived their send, and say why they are still
 * on screen.
 *
 * Stuck rows read as "Signed / Approving" forever, which is exactly what a live
 * send looks like, so there is no way to tell a hung spend from debris left by
 * one that succeeded without knowing when each row was written and whether the
 * expiry pass is even reaching it.
 */
function reportStuckOutbound(
  rows: ActivityEntry[],
  now: number,
  outcome: string
): void {
  const stuck = rows.filter(
    (e) =>
      e.status === "pending" &&
      e.kind === "spent" &&
      !e.txid &&
      now - e.at >= 90_000
  );
  if (stuck.length === 0) return;
  if (now - lastStuckReportAt < STUCK_REPORT_INTERVAL_MS) return;
  lastStuckReportAt = now;
  const detail = stuck
    .slice(0, 6)
    .map(
      (e) =>
        `${e.method}/${e.sats}sat age=${Math.round(
          (now - e.at) / 1000
        )}s id=${e.id} pending=${e.pendingId ?? "none"} item=${
          e.item ? (e.item.name?.trim() || "unnamed").replace(/\s+/g, "_") : "none"
        }`
    )
    .join(" · ");
  console.warn(
    `[activity] ${stuck.length} outbound row(s) stuck past 90s — ${outcome}: ${detail}`
  );
}

/**
 * Resolve Sending… rows older than `maxAgeMs` when they never reached a txid.
 *
 * A priced row is a real attempted send, so keep it as a terminal failure with
 * the reason. A zero-sat, item-less row is only an approval placeholder: it
 * names no transaction, amount, or custody event, and old builds could strand
 * it after the successful transaction row arrived. Drop that UI phantom.
 */
export function expireStaleOutboundPending(
  maxAgeMs = STALE_OUTBOUND_MS,
  now = Date.now(),
  opts?: { force?: boolean }
): number {
  // A hung send still holds spend priority after the pill watchdog fires.
  // Failing a *priced* Activity row while that work is alive made Sending…
  // vanish and look like a timeout even though nothing had returned yet. An
  // approval placeholder is never that send — it carries no amount and no
  // item — so it is swept either way, otherwise a busy wallet keeps painting
  // "Approving" beside the transaction row that already succeeded.
  const yielding = shouldYieldChainIngestToSpend();
  const prev = readAll();
  reportStuckOutbound(
    prev,
    now,
    yielding ? "a spend holds priority" : "expiry ran"
  );
  let expired = 0;
  const entries = prev.flatMap((e) => {
    if (e.status !== "pending" || e.kind !== "spent") return e;
    if (e.txid) return e;
    if (now - e.at < maxAgeMs) return e;
    if (e.sats <= 0 && !e.item) {
      expired += 1;
      console.info(
        `[activity] removed orphan approval placeholder id=${e.id} pending=${
          e.pendingId ?? "none"
        }`
      );
      return [];
    }
    // The watchdog already gave the spend up. Leaving the row pending makes
    // Activity call an unsigned attempt Signed.
    if (yielding && !opts?.force) return e;
    expired += 1;
    const name = e.item?.name?.trim();
    return [{
      ...e,
      status: "failed" as const,
      failureReason:
        "Send timed out — signing took too long and nothing was broadcast",
      note: name ? `${name} was not sent` : "Collectable was not sent",
    }];
  });
  if (expired > 0) {
    writeAll(entries);
    void import("./chainedChangeHeal").then(
      ({ scheduleHealAfterSendCleanup }) => scheduleHealAfterSendCleanup()
    );
  }
  return expired;
}

/**
 * When the next pending row outlives its window: a Verifying… receive at
 * `at + 120s`, a Sending… row that never reached a txid at `at + 90s`.
 */
export function nextPendingExpiryAt(
  entries: readonly ActivityEntry[]
): number | null {
  let next = Infinity;
  for (const e of entries) {
    if (e.status !== "pending") continue;
    if (e.kind === "earned") next = Math.min(next, e.at + STALE_INBOUND_MS);
    else if (e.kind === "spent" && !e.txid) {
      next = Math.min(next, e.at + STALE_OUTBOUND_MS);
    }
  }
  return Number.isFinite(next) ? next : null;
}

/**
 * A priced Sending… row past its deadline waits while a spend holds priority,
 * and a spend hold can lapse without telling anyone, so look again this soon.
 */
const EXPIRY_RECHECK_MS = 5_000;

let expiryWatchers = 0;
let expiryTimer: ReturnType<typeof setTimeout> | undefined;
let expiryDueAt = Infinity;
let expiryRecheckAt = 0;
let unsubExpiryWrites: (() => void) | null = null;
const projectedStaleIds = new Set<string>();

function clearExpiryTimer(): void {
  if (expiryTimer !== undefined) clearTimeout(expiryTimer);
  expiryTimer = undefined;
  expiryDueAt = Infinity;
}

function runActivityExpiry(): void {
  clearExpiryTimer();
  expiryRecheckAt = Date.now() + EXPIRY_RECHECK_MS;
  expireStaleInboundPending(STALE_INBOUND_MS);
  expireStaleOutboundPending(STALE_OUTBOUND_MS);
  // A placeholder whose removal a full store refused is hidden at read time,
  // which only shows once the feed recomposes.
  const now = Date.now();
  const stale = readAll().filter((e) => isStaleApprovalPlaceholder(e, now));
  const staleIds = new Set(stale.map((e) => e.id));
  for (const id of projectedStaleIds) if (!staleIds.has(id)) projectedStaleIds.delete(id);
  const unseen = stale.filter((e) => !projectedStaleIds.has(e.id));
  if (unseen.length > 0) {
    for (const e of unseen) projectedStaleIds.add(e.id);
    writeGeneration += 1;
    for (const cb of listeners) cb();
  }
  armActivityExpiry();
}

function armActivityExpiry(): void {
  if (expiryWatchers === 0) return;
  const due = nextPendingExpiryAt(readAll());
  if (due == null) {
    clearExpiryTimer();
    return;
  }
  const now = Date.now();
  const at = due > now ? due : Math.max(now, expiryRecheckAt);
  if (expiryTimer !== undefined && expiryDueAt === at) return;
  clearExpiryTimer();
  expiryDueAt = at;
  expiryTimer = setTimeout(runActivityExpiry, at - now);
}

/**
 * Expire pending rows at each row's own deadline while anyone watches the feed.
 * Re-arms on every write and account switch; returns the release.
 */
export function watchActivityExpiry(): () => void {
  expiryWatchers += 1;
  if (expiryWatchers === 1) {
    unsubExpiryWrites = subscribeAppActivity(armActivityExpiry);
  }
  armActivityExpiry();
  let released = false;
  return () => {
    if (released) return;
    released = true;
    expiryWatchers -= 1;
    if (expiryWatchers > 0) return;
    unsubExpiryWrites?.();
    unsubExpiryWrites = null;
    clearExpiryTimer();
  };
}

/**
 * Archive debris from legacy oversized bulk attempts that could never be sent.
 *
 * Older builds wrote one unsigned failed row per selected item, leaving
 * hundreds of identical errors.
 * No txid means there is no cheque or custody state to preserve.
 */
export function archiveOversizedBulkSendDebris(maxItems = 25): number {
  const prev = readAll();
  const groups = new Map<string, ActivityEntry[]>();
  for (const entry of prev) {
    const group = entry.sendGroupId?.trim();
    if (
      !group ||
      entry.txid ||
      entry.kind !== "spent" ||
      entry.status !== "failed" ||
      isArchivedActivity(entry)
    ) {
      continue;
    }
    const rows = groups.get(group);
    if (rows) rows.push(entry);
    else groups.set(group, [entry]);
  }
  const debrisIds = new Set(
    [...groups.values()]
      .filter((rows) => rows.length > maxItems)
      .flatMap((rows) => rows.map((entry) => entry.id))
  );
  if (debrisIds.size === 0) return 0;
  const archivedAt = Date.now();
  writeAll(
    prev.map((entry) =>
      debrisIds.has(entry.id) ? { ...entry, archivedAt } : entry
    )
  );
  return debrisIds.size;
}

/** Drop every Activity row for txids already proven invalid/ghosted. */
export function removeActivityForTxids(txids: string[]): number {
  const missing = new Set(
    txids
      .map((t) => t.trim().toLowerCase())
      .filter((t) => /^[0-9a-f]{64}$/.test(t) && !txHadArcadeSubmitContact(t))
  );
  if (missing.size === 0) return 0;
  const prev = readAll();
  const next = prev.filter((e) => {
    const txid = e.txid?.toLowerCase();
    return !txid || !missing.has(txid);
  });
  const removed = prev.length - next.length;
  if (removed > 0) writeAll(next);
  return removed;
}

/** Activity row hidden from the feed but still in durable storage. */
export function isArchivedActivity(entry: ActivityEntry): boolean {
  // A deposit's burial is the state of its deposit row, never a row of its own.
  if (entry.method === "wltc-proven") return true;
  if (isRetiredWltcTokenRow(entry)) return true;
  return typeof entry.archivedAt === "number" && entry.archivedAt > 0;
}

function readVisible(): ActivityEntry[] {
  return readAll().filter((entry) => !isArchivedActivity(entry));
}

/** Hide one Activity row (archive). Never mutates or cancels a transaction. */
export function archiveActivityById(id: string): boolean {
  const key = id.trim();
  if (!key) return false;
  const at = Date.now();
  const prev = readAll();
  let changed = false;
  const next = prev.map((entry) => {
    if (entry.id !== key || isArchivedActivity(entry)) return entry;
    changed = true;
    return { ...entry, archivedAt: at };
  });
  if (!changed) {
    // A ledger row is hidden by storing it archived: the stored row then owns
    // its txid, so the projection stops showing it.
    const ledger = prev.some((entry) => entry.id === key)
      ? null
      : ledgerActivityById(key);
    if (!ledger) return false;
    next.push({ ...ledger, archivedAt: at });
  }
  writeAll(next);
  return true;
}

/** @deprecated name — archives the row instead of deleting it. */
/**
 * Rewrite rows an older build stored in a shape the feed no longer reads.
 * `upgrade` returns the replacement or null to keep the row; id and time stay,
 * so the row keeps its place. Returns how many rows changed.
 */
export function upgradeActivityRows(
  upgrade: (entry: ActivityEntry) => Omit<ActivityEntry, "id" | "at"> | null
): number {
  const entries = readAll();
  let changed = 0;
  const next = entries.map((entry) => {
    const replaced = upgrade(entry);
    if (!replaced) return entry;
    changed += 1;
    return {
      ...replaced,
      id: entry.id,
      at: entry.at,
      ...(replaced.item ? { item: normalizeActivityItem(replaced.item) } : {}),
    } as ActivityEntry;
  });
  if (changed > 0) writeAll(next);
  return changed;
}

export function removeActivityById(id: string): boolean {
  return archiveActivityById(id);
}

/**
 * How many failed send rows are in local history right now.
 *
 * `keep` excludes rows from the count — same predicate shape as
 * {@link removeFailedActivity}. Bulk clear still re-checks signed rows on
 * chain: a live send whose inputs are unspent is not removed even if it was
 * counted here.
 */
export function countFailedActivity(
  keep?: (entry: ActivityEntry) => boolean
): number {
  return readVisible().reduce(
    (n, e) => (e.status === "failed" && !keep?.(e) ? n + 1 : n),
    0
  );
}

/** Failed send rows currently visible in Activity, in store order. */
export function listFailedActivity(): ActivityEntry[] {
  return readVisible().filter((e) => e.status === "failed");
}

/** Archived rows kept for heal scans and history backup. */
export function listArchivedActivity(): ActivityEntry[] {
  return readAll().filter(isArchivedActivity);
}

/**
 * Drop failed send rows in one write, minus anything `keep` protects.
 *
 * Most failed rows are local-only bookkeeping — unsigned attempts never bound
 * coins to a signed transaction. A signed send is only safe to drop once its
 * inputs are already spent on chain; callers exclude live ones via `keep`.
 * Local reservation repair is the caller's job (see `clearSpendAttempt`); this
 * only edits the history list. Returns how many rows were removed.
 */
export function removeFailedActivity(
  keep?: (entry: ActivityEntry) => boolean
): number {
  const prev = readAll();
  const at = Date.now();
  let archived = 0;
  const next = prev.map((entry) => {
    if (
      entry.status !== "failed" ||
      keep?.(entry) ||
      isArchivedActivity(entry)
    ) {
      return entry;
    }
    archived += 1;
    return { ...entry, archivedAt: at };
  });
  if (archived > 0) writeAll(next);
  return archived;
}

const TXID_HEX = /^[0-9a-f]{64}$/i;

/** Txids from visible + archived Activity — used by UTXO heal from history. */
export function collectActivityTxids(): {
  txids: Set<string>;
  archived: number;
  total: number;
} {
  const all = readAll();
  const txids = new Set<string>();
  let archived = 0;
  for (const row of all) {
    if (isArchivedActivity(row)) archived += 1;
    const txid = row.txid?.trim().toLowerCase();
    if (txid && TXID_HEX.test(txid)) txids.add(txid);
  }
  return { txids, archived, total: all.length };
}

/**
 * Remove Activity rows only after another subsystem records explicit terminal
 * invalidity (hard reject / proven conflict) in `ghostTxSuppress`.
 * Explorer absence never enters that set and never removes history.
 *
 * Item rows are excluded at every status. A `peerDeliver` settle is broadcast by
 * the **payee**, so a 404 means they have not broadcast yet — not that the
 * transfer never happened. The tip has already left the basket by then, so
 * deleting the row destroys the only record of the send and the details panel
 * falls back to "Transaction not found".
 */
export async function pruneMissingOnChainActivity(
  _chain: import("./vault").Chain,
  _exists: (
    txid: string,
    chain: import("./vault").Chain
  ) => Promise<boolean | null>,
  opts?: { minAgeMs?: number; pendingMinAgeMs?: number; limit?: number }
): Promise<number> {
  const settledMinAgeMs = opts?.minAgeMs ?? 10 * 60_000;
  const pendingMinAgeMs = opts?.pendingMinAgeMs ?? 60_000;
  const limit = opts?.limit ?? 40;
  const now = Date.now();
  const prev = readAll();
  const candidates = prev
    .filter((e) => {
      if (!e.txid || !/^[0-9a-f]{64}$/i.test(e.txid)) return false;
      if (activityRowIsItem(e)) return false;
      const age = now - e.at;
      if (e.status === "pending") return age >= pendingMinAgeMs;
      if (age < settledMinAgeMs) return false;
      return e.kind === "spent" || e.kind === "earned";
    })
    .slice(0, limit);

  if (candidates.length === 0) return 0;

  const missing = new Set<string>();
  for (const row of candidates) {
    const txid = row.txid!.toLowerCase();
    if (missing.has(txid)) continue;
    if (txHadArcadeSubmitContact(txid)) continue;
    if (isGhostTxSuppressed(txid)) {
      missing.add(txid);
    }
  }
  if (missing.size === 0) return 0;

  const next = prev.filter((e) => {
    const txid = e.txid?.toLowerCase();
    if (!txid || !missing.has(txid)) return true;
    return false;
  });
  const removed = prev.length - next.length;
  if (removed > 0) writeAll(next);
  return removed;
}

/**
 * Activity "Verifying…" must match inventory. When a tip is already held
 * (and especially when authenticity has settled), clear stale pending rows
 * so UI is not a second conflicting state.
 *
 * @returns how many rows were settled.
 */
export function reconcilePendingActivityWithHeldItems(
  held: Array<{
    outpoint: string;
    proven?: boolean;
    name?: string;
    origin?: string;
  }>
): number {
  if (!held.length) return 0;
  const byOutpoint = new Map(
    held
      .map((h) => {
        const op = normalizeActivityOutpoint(h.outpoint);
        return op ? ([op, h] as const) : null;
      })
      .filter(
        (row): row is readonly [string, (typeof held)[number]] => row != null
      )
  );
  if (byOutpoint.size === 0) return 0;

  const entries = [...readAll()];
  let changed = 0;
  for (let i = 0; i < entries.length; i++) {
    const entry = entries[i]!;
    if (entry.status !== "pending" || entry.kind !== "earned") continue;
    const op = entry.item?.outpoint
      ? normalizeActivityOutpoint(entry.item.outpoint)
      : "";
    if (!op) continue;
    const item = byOutpoint.get(op);
    if (!item) continue;
    // Owned in inventory ⇒ ingest finished. Pending was only for pre-paint.
    entries[i] = {
      ...entry,
      status: undefined,
      item: {
        name: item.name?.trim() || entry.item?.name || "Collectable",
        origin:
          item.origin?.trim() ||
          entry.item?.origin ||
          `${op.replace(".", "_")}`,
        outpoint: op,
        ...(entry.item?.imageUrl ? { imageUrl: entry.item.imageUrl } : {}),
        ...(entry.item?.app ? { app: entry.item.app } : {}),
      },
    };
    changed += 1;
  }
  if (changed > 0) writeAll(entries);
  return changed;
}

/**
 * A pending item receive can outlive the tip: the user received it and later
 * spent it before the authenticity/list pass settled its "Verifying…" row.
 * Proven-spent means the receive happened; settle the history row rather than
 * deleting it or leaving Activity inconsistent with Collectables.
 */
export function reconcilePendingItemActivityWithSpentOutpoints(
  outpoints: string[]
): number {
  const spent = new Set(
    outpoints.map(normalizeActivityOutpoint).filter(Boolean)
  );
  if (spent.size === 0) return 0;

  const entries = [...readAll()];
  let changed = 0;
  for (let i = 0; i < entries.length; i += 1) {
    const entry = entries[i]!;
    if (
      entry.status !== "pending" ||
      entry.kind !== "earned" ||
      !activityRowIsItem(entry)
    ) {
      continue;
    }
    const outpoint = entry.item?.outpoint
      ? normalizeActivityOutpoint(entry.item.outpoint)
      : "";
    if (!outpoint || !spent.has(outpoint)) continue;
    entries[i] = { ...entry, status: undefined };
    changed += 1;
  }
  if (changed > 0) writeAll(entries);
  return changed;
}

/** Non-tx wallet action (permission decision, friend, disconnect, …). */
export function recordWalletEvent(args: {
  origin?: string;
  method: string;
  note: string;
  sats?: number;
  txid?: string;
  item?: ActivityItem;
  status?: ActivityStatus;
  failureReason?: string;
  pendingId?: string;
  /** Wallet job that wrote it; the feed shows the job's row instead while it runs. */
  sendGroupId?: string;
}): void {
  recordAppActivity({
    origin: args.origin ?? WALLET_ACTIVITY_ORIGIN,
    kind: "event",
    sats: Math.max(0, Math.trunc(args.sats ?? 0)),
    method: args.method,
    note: args.note.trim().slice(0, 160),
    ...(args.txid ? { txid: args.txid } : {}),
    ...(args.item ? { item: args.item } : {}),
    ...(args.status ? { status: args.status } : {}),
    ...(args.failureReason ? { failureReason: args.failureReason } : {}),
    ...(args.pendingId ? { pendingId: args.pendingId } : {}),
    ...(args.sendGroupId ? { sendGroupId: args.sendGroupId } : {}),
  });
}

export function isIndexExpansionActivity(entry: ActivityEntry): boolean {
  return entry.method === "index-install" || entry.method === "index-sync";
}

export const UTXO_HEAL_METHOD = "utxo-heal";

/** Note on a collectable moved in from a saved import source. */
export const IMPORTED_COLLECTABLE_NOTE = "Imported collectable";

export function isUtxoHealActivity(entry: ActivityEntry): boolean {
  return entry.method === UTXO_HEAL_METHOD;
}

/** Overlay refused a listing that already has a txid. Rewrite that row as failed. */
export function failMarketListingActivity(args: {
  txid?: string;
  reason: string;
}): void {
  const txid = args.txid?.trim().toLowerCase();
  if (!txid) return;
  const reason =
    args.reason.trim().slice(0, 280) || "Could not publish listing";
  writeAll(
    readAll().map((entry) => {
      if (entry.method !== "market-list") return entry;
      if ((entry.txid || "").toLowerCase() !== txid) return entry;
      return {
        ...entry,
        status: "failed" as const,
        failureReason: reason,
        note: entry.note?.startsWith("Listed ")
          ? `Failed: ${entry.note}`
          : entry.note || "Listing failed",
      };
    })
  );
}

const UNPUBLISHED_NOTE_PREFIX = "Not published: ";

function rewriteMarketListingNote(
  txid: string | undefined,
  rewrite: (note: string | undefined) => string | undefined,
): void {
  const id = txid?.trim().toLowerCase();
  if (!id) return;
  writeAll(
    readAll().map((entry) => {
      if (entry.method !== "market-list") return entry;
      if ((entry.txid || "").toLowerCase() !== id) return entry;
      return { ...entry, note: rewrite(entry.note) };
    })
  );
}

/**
 * The listing is on chain but the index does not carry it. Not a failure:
 * the row stays live so dismissing it cannot release an offer that exists.
 */
export function noteMarketListingUnpublished(args: {
  txid?: string;
  reason: string;
}): void {
  rewriteMarketListingNote(args.txid, (note) => {
    const base = note?.startsWith(UNPUBLISHED_NOTE_PREFIX)
      ? note.slice(UNPUBLISHED_NOTE_PREFIX.length)
      : note || "Listing";
    return `${UNPUBLISHED_NOTE_PREFIX}${base}`;
  });
}

export function noteMarketListingPublished(args: { txid?: string }): void {
  rewriteMarketListingNote(args.txid, (note) =>
    note?.startsWith(UNPUBLISHED_NOTE_PREFIX)
      ? note.slice(UNPUBLISHED_NOTE_PREFIX.length)
      : note
  );
}

/** True when the row is a permission / friend / other non-money action. */
export function isEventActivity(entry: ActivityEntry): boolean {
  return entry.kind === "event";
}

/** Failed on-chain market listing the overlay rejected (amt/origin mismatch, etc.). */
export function isFailedMarketListingActivity(entry: ActivityEntry): boolean {
  return (
    entry.status === "failed" &&
    (entry.method === "market-list" || entry.method === "market-cancel")
  );
}

function normalizeActivityItem(
  raw: ActivityItem | undefined
): ActivityItem | undefined {
  if (!raw || typeof raw !== "object") return undefined;
  const name = typeof raw.name === "string" ? raw.name.trim() : "";
  const origin = typeof raw.origin === "string" ? raw.origin.trim() : "";
  if (!name || !origin) return undefined;
  const amt =
    typeof raw.amt === "string" && /^\d+$/.test(raw.amt.trim())
      ? raw.amt.trim()
      : undefined;
  const decRaw = raw.dec;
  const dec =
    typeof decRaw === "number" &&
    Number.isInteger(decRaw) &&
    decRaw >= 0 &&
    decRaw <= 18
      ? decRaw
      : undefined;
  // Bytes this device holds outrank a stored `/content/` URL: a fresh mint is
  // not indexed yet, so the recorded URL 404s while the art sits on disk.
  const imageUrl =
    getItemArtDataUrl(origin) ??
    (typeof raw.imageUrl === "string" && raw.imageUrl.trim()
      ? raw.imageUrl.trim()
      : undefined);
  return {
    name: name.slice(0, 80),
    origin,
    ...(typeof raw.outpoint === "string" && raw.outpoint.trim()
      ? { outpoint: raw.outpoint.trim() }
      : {}),
    ...(imageUrl ? { imageUrl } : {}),
    ...(typeof raw.app === "string" && raw.app.trim()
      ? { app: raw.app.trim().slice(0, 40) }
      : {}),
    ...(typeof raw.tokenId === "string" && raw.tokenId.trim()
      ? { tokenId: raw.tokenId.trim().toLowerCase() }
      : {}),
    ...(amt ? { amt } : {}),
    ...(dec != null ? { dec } : {}),
    ...(typeof raw.icon === "string" && raw.icon.trim()
      ? { icon: raw.icon.trim().toLowerCase().replace(".", "_") }
      : {}),
    ...(isCoinChain(raw.backedBy) ? { backedBy: raw.backedBy } : {}),
  };
}

/** True when this row is a collectable transfer (not a BSV payment). */
/** True when the row is a collectable / ordinal tip transfer. */
export function isItemActivity(entry: ActivityEntry): boolean {
  if (isTokenActivity(entry)) return true;
  return (
    Boolean(entry.item) ||
    entry.method === "send-collectable" ||
    /collectable|1sat|ordinal/i.test(entry.method)
  );
}

/** True when the row moves a token or coin (Collect → Tokens). */
export function isTokenActivity(entry: ActivityEntry): boolean {
  if (entry.item?.tokenId?.trim()) return true;
  if (isCoinPaymentActivity(entry)) return true;
  return (
    entry.method === "receive-token" ||
    entry.method === "send-token" ||
    entry.method === "mint-token" ||
    /fungible|receive-token|send-token|mint-token/i.test(entry.method)
  );
}

/** True when this row is a token create / issue (not a transfer). */
export function isMintTokenActivity(entry: ActivityEntry): boolean {
  if (entry.method === "mint-token") return true;
  return isTokenActivity(entry) && /\bmint\b/i.test(entry.note ?? "");
}

/** True when this row records a collectable created by the connected app. */
export function isMintCollectableActivity(entry: ActivityEntry): boolean {
  return (
    entry.method === "mint-collectable" &&
    !isTokenActivity(entry) &&
    Boolean(entry.item)
  );
}

/** True only for irreversible on-chain asset destruction. */
export function isBurnActivity(entry: ActivityEntry): boolean {
  return entry.method === "burn-token" || entry.method === "burn-collectable";
}

function activityOutpointKey(outpoint: string | undefined | null): string {
  return (outpoint ?? "")
    .trim()
    .toLowerCase()
    .replace(/\.(\d+)$/, "_$1");
}

/**
 * Pending Activity row for this tip — durable while burns queue behind
 * `runExclusiveSpend` even after payment progress cleared for the prior tx.
 */
export function findPendingOutpointFlight(
  outpoint: string | undefined | null
): ActivityEntry | null {
  const key = activityOutpointKey(outpoint);
  if (!key) return null;
  for (const entry of readAll()) {
    if (entry.status !== "pending") continue;
    if (entry.kind !== "spent" && entry.kind !== "earned") continue;
    const op = entry.item?.outpoint;
    if (!op) continue;
    if (activityOutpointKey(op) !== key) continue;
    return entry;
  }
  return null;
}

/** Inventory / details badge verb from a pending Activity row. */
export function pendingOutpointFlightVerb(
  outpoint: string | undefined | null
): string | null {
  const entry = findPendingOutpointFlight(outpoint);
  if (!entry) return null;
  if (isBurnActivity(entry)) return "Burning";
  if (entry.method === "market-list") return "Listing";
  if (entry.method === "market-cancel") return "Cancelling";
  if (entry.method === "purchaseMarketListing") return "Buying";
  return "Sending";
}

/**
 * Format an integer token `amt` with its decimals for activity rows.
 * Kept local so appActivity does not import the full fungibles stack.
 */
export function formatActivityTokenAmt(amt: string, dec = 0): string {
  const safeDec = Number.isInteger(dec) && dec >= 0 && dec <= 18 ? dec : 0;
  const digits = String(amt).replace(/\D/g, "") || "0";
  if (safeDec === 0) {
    try {
      return BigInt(digits).toLocaleString("en-US");
    } catch {
      return digits;
    }
  }
  const padded = digits.padStart(safeDec + 1, "0");
  const whole = padded.slice(0, -safeDec) || "0";
  const frac = padded.slice(-safeDec).replace(/0+$/, "");
  let wholeFmt = whole;
  try {
    wholeFmt = BigInt(whole).toLocaleString("en-US");
  } catch {
    // keep raw
  }
  return frac ? `${wholeFmt}.${frac}` : wholeFmt;
}

/** Quantity label for a token row, or null when amt was never stored. */
export function activityTokenQuantity(
  item: ActivityItem | undefined
): string | null {
  if (!item?.amt?.trim()) return null;
  return formatActivityTokenAmt(item.amt, item.dec ?? 0);
}

/** The chain a native coin row moved coins on (`ltc-receive`, `doge-send`, …, and earlier builds' wLTC deposit rows); null for every other row. */
export function coinActivityChain(entry: Pick<ActivityEntry, "method">): CoinChain | null {
  if (entry.method === "wltc-credit" || entry.method === "wltc-withdraw") return "ltc";
  const [chain, leg] = entry.method.split("-");
  return isCoinChain(chain) && (leg === "receive" || leg === "send") ? chain : null;
}

/** The chain a native coin payment row (received or paid, never an earlier build's wLTC row) moved its coin on; null for any other row. */
export function coinPaymentChain(entry: Pick<ActivityEntry, "method">): CoinChain | null {
  return entry.method.startsWith("wltc-") ? null : coinActivityChain(entry);
}

/** A native coin received or paid: a quantity of the coin, moved on its own chain. */
export function isCoinPaymentActivity(entry: ActivityEntry): boolean {
  return coinPaymentChain(entry) !== null;
}

/**
 * The network a row's coins moved on, when it is not BSV: coin rows are
 * shown like token rows, but the coin itself only ever moves on its own
 * chain. Null for BSV rows, where the BSV mark already says it.
 */
export function activityNetworkLabel(entry: ActivityEntry): string | null {
  const chain = coinActivityChain(entry);
  return chain ? `On ${COIN_INFO[chain].label}` : null;
}

/** An earlier build's wLTC token row (mint, burn, self-transfer on BSV). Litecoin is held natively now, so it stands for no value. */
function isRetiredWltcTokenRow(entry: ActivityEntry): boolean {
  return entry.item?.backedBy === "ltc" && coinActivityChain(entry) === null;
}

/** Right-column amount for token rows (signed quantity). */
export function activityTokenAmountDisplay(entry: ActivityEntry): string {
  const qty = activityTokenQuantity(entry.item);
  if (!qty) {
    if (isMintTokenActivity(entry)) return "Minted";
    return entry.kind === "spent" ? "Sent" : "Received";
  }
  if (isMintTokenActivity(entry) || entry.kind === "earned") return `+${qty}`;
  return `−${qty}`;
}

/**
 * Breadcrumb / empty-state label for an activity detail.
 * Prefer "Transaction" — reserve "Payment" for explicit BSV payments (app money).
 */
export function activityDetailLabel(
  entry: ActivityEntry
): "Payment" | "Transaction" | "Activity" {
  if (isEventActivity(entry)) return "Activity";
  if (isItemActivity(entry)) return "Transaction";
  if (entry.origin !== WALLET_ACTIVITY_ORIGIN) return "Payment";
  return "Transaction";
}

/**
 * Breadcrumb for a selected row. Event rows already title themselves
 * (“List item for sale”); repeating “Activity / Activity” is noise.
 */
export function activityNavLabel(entry: ActivityEntry): string {
  if (isEventActivity(entry)) {
    const title = activityEntryTitle(entry).trim();
    return title || "Activity";
  }
  return activityDetailLabel(entry);
}

export function clearAppActivity(origin?: string): void {
  if (!origin) {
    writeAll([]);
    return;
  }
  const key = normalizeAppHost(origin);
  writeAll(readAll().filter((e) => e.origin !== key));
}

export function getAppMoneySummary(origin: string): AppMoneySummary {
  const key = normalizeAppHost(origin);
  const cutoff = Date.now() - DAY_MS;
  let spent24h = 0;
  let earned24h = 0;
  let spentAll = 0;
  let earnedAll = 0;
  for (const e of readAll()) {
    if (e.origin !== key) continue;
    // Collectable tip sats are not BSV payment volume.
    if (isItemActivity(e)) continue;
    if (e.kind === "spent") {
      spentAll += e.sats;
      if (e.at >= cutoff) spent24h += e.sats;
    } else {
      earnedAll += e.sats;
      if (e.at >= cutoff) earned24h += e.sats;
    }
  }
  return { spent24h, earned24h, spentAll, earnedAll };
}

/** Latest activity timestamp for an origin (0 if none). */
export function getAppLastActivityAt(origin: string): number {
  const key = normalizeAppHost(origin);
  let latest = 0;
  for (const e of readAll()) {
    if (e.origin !== key) continue;
    if (e.at > latest) latest = e.at;
  }
  return latest;
}

/** Total sats moved (spent + earned) for ranking connected apps. */
export function getAppActivityVolume(origin: string): number {
  const money = getAppMoneySummary(origin);
  return money.spentAll + money.earnedAll;
}

/** Spent satoshis for an origin since `sinceMs` (inclusive). */
export function getSpentSatsSince(
  origin: string | undefined,
  sinceMs: number,
  excludedTxids: ReadonlySet<string> = new Set()
): number {
  const key = normalizeAppHost(origin);
  let total = 0;
  for (const e of readAll()) {
    if (e.origin !== key || e.kind !== "spent") continue;
    if (e.txid && excludedTxids.has(e.txid)) continue;
    if (isItemActivity(e)) continue;
    if (e.at >= sinceMs) total += e.sats;
  }
  return total;
}

function activityTipKey(outpoint: string | undefined | null): string | null {
  const value = outpoint?.trim().toLowerCase().replace(/_/g, ".");
  return value || null;
}

/**
 * Stable identity for the event a row describes.
 *
 * `id` is minted from the clock when a row is written, so the same transaction
 * recorded twice — a local write plus a restored history replica, a re-import,
 * a reinstall — carries a different `id` every time. Anything that remembers
 * rows by `id` therefore forgets them, which is why the newest row kept
 * announcing itself as an arrival. What the transaction *is* does not change:
 * its txid, or for an item transfer its tip outpoint.
 *
 * The optimistic live outbound row is keyed as the in-flight pending for that
 * tip, not by the clock, so Sending… can settle into Sent on the same list node.
 */
export function activityEntryKey(entry: ActivityEntry): string {
  const kind = entry.kind;
  const txid = entry.txid?.trim().toLowerCase();
  const outpoint = activityTipKey(entry.item?.outpoint);
  const pendingId = entry.pendingId?.trim();
  const live =
    entry.id === "live-outbound-send" || pendingId === "live-outbound-send";
  const tokenId = entry.item?.tokenId?.trim().toLowerCase();

  if (live) {
    if (tokenId) return `token:${tokenId}:${kind}:pending`;
    if (outpoint) return `item:${outpoint}:${kind}:pending`;
    return `live-outbound:${kind}`;
  }

  // Item / token tips: outpoint is the durable identity (one tx can carry many
  // tips). One tip can still be spent by more than one attempt — a send whose
  // tip came back unspent and was sent again — so the spending txid separates
  // those rows. Attempts that died before signing have no txid to separate them
  // and are local-only, so their row id is both unique and as durable as they
  // get. Without either, React saw duplicate keys and dropped a row.
  if (tokenId) {
    if (txid) return `token:${tokenId}:${kind}:${txid}`;
    if (pendingId) return `token:${tokenId}:${kind}:${pendingId}`;
    if (entry.status === "pending") return `token:${tokenId}:${kind}:pending`;
    return `token:${tokenId}:${kind}:${entry.id}`;
  }
  if (outpoint) {
    if (txid) return `item:${outpoint}:${kind}:${txid}`;
    if (pendingId) return `item:${outpoint}:${kind}:${pendingId}`;
    if (entry.status === "pending") return `item:${outpoint}:${kind}:pending`;
    return `item:${outpoint}:${kind}:${entry.id}`;
  }
  if (txid) {
    // Item receive before the tip outpoint is known — stay on the tx so the
    // settled row can inherit this identity in {@link activityEntryContinues}.
    if (entry.item) return `tx:${txid}:${kind}:item`;
    return `tx:${txid}:${kind}`;
  }
  if (kind === "event") {
    if (entry.method === UTXO_HEAL_METHOD && entry.pendingId) {
      return `event:utxo-heal:${entry.pendingId}`;
    }
    if (entry.pendingId) return `event:${entry.pendingId}`;
    const pack = entry.item?.origin?.trim().toLowerCase();
    if (
      pack &&
      (entry.method === "index-install" || entry.method === "index-sync")
    ) {
      return `event:pack:${pack}`;
    }
    return `event:${entry.at}:${entry.method}:${entry.note ?? ""}`;
  }
  if (pendingId) return `pending:${pendingId}:${kind}`;
  if (entry.status === "pending") return `pending:${kind}:${entry.id}`;
  // Nothing on-chain to key on (a local-only row): the timestamp it was written
  // with is as stable as this row gets.
  return `at:${entry.at}:${kind}:${entry.sats}`;
}

/**
 * True when `next` is the same feed row as `prev` after a send/receive settles.
 * Used so React can keep the list node mounted across Sending… → Sent.
 */
export function activityEntryContinues(
  prev: ActivityEntry,
  next: ActivityEntry
): boolean {
  if (prev.id === next.id) return true;
  if (prev.kind !== next.kind) return false;
  const prevPending = prev.pendingId?.trim();
  const nextPending = next.pendingId?.trim();
  if (
    prevPending &&
    nextPending &&
    prevPending === nextPending &&
    prevPending !== "live-outbound-send"
  ) {
    return true;
  }
  const prevLive =
    prev.id === "live-outbound-send" || prevPending === "live-outbound-send";
  const nextLive =
    next.id === "live-outbound-send" || nextPending === "live-outbound-send";
  const prevOp = activityTipKey(prev.item?.outpoint);
  const nextOp = activityTipKey(next.item?.outpoint);
  const prevToken = prev.item?.tokenId?.trim().toLowerCase();
  const nextToken = next.item?.tokenId?.trim().toLowerCase();
  if (prevLive || nextLive) {
    if (prevToken && prevToken === nextToken) return true;
    if (prevOp && prevOp === nextOp) return true;
    if (!prevOp && !nextOp && !prev.item && !next.item) return true;
  }
  const prevTx = prev.txid?.trim().toLowerCase();
  const nextTx = next.txid?.trim().toLowerCase();
  if (prevTx && nextTx && prevTx === nextTx) {
    if (prevToken || nextToken)
      return Boolean(prevToken && prevToken === nextToken);
    if (prev.item || next.item) {
      if (!prevOp || !nextOp) return true;
      return prevOp === nextOp;
    }
    return !prev.item && !next.item;
  }
  return false;
}

const GENERIC_EVENT_NOTES = new Set([
  "",
  "action",
  "activity",
  "allowed",
  "approved",
  "request",
  "event",
]);

function eventFallbackTitle(method: string, origin?: string): string {
  const trimmed = method.trim();
  const normalized = trimmed.toLowerCase();
  const stripped = normalized.startsWith("solana:")
    ? normalized.slice("solana:".length)
    : normalized;
  const isAppOrigin =
    Boolean(origin?.trim()) &&
    origin !== WALLET_ACTIVITY_ORIGIN &&
    origin !== "wallet";
  const appName = isAppOrigin ? appDisplayName(origin) : "";
  switch (stripped) {
    case "connect":
      return appName ? `Connected ${appName}` : "Connected app";
    case "connect-deny":
      return appName ? `Denied ${appName}` : "Denied connection";
    case "disconnect":
      return appName ? `Disconnected ${appName}` : "Disconnected app";
    case "approve":
      return appName ? `Approved ${appName} request` : "Approved request";
    case "deny":
      return appName ? `Denied ${appName} request` : "Denied request";
    case "add-friend":
      return "Added friend";
    case "forget-collectable":
      return "Forgot collectable";
    case "market-list":
    case "direct-offer-list":
      return "Listed item";
    case "market-cancel":
    case 
    "direct-offer-cancel":
      return "Cancelled listing";
    case "device-added":
      return "Added device";
    case "device-removed":
      return "Removed device";
    case "account-send":
      return "Sent wallet account";
    case "account-receive":
      return "Received wallet account";
    case "createaction":
      return "Created transaction";
    case "signaction":
      return "Signed transaction";
    case "abortaction":
      return "Aborted transaction";
    case "internalizeaction":
      return "Accepted incoming funds";
    case "createsignature":
    case "signmessage":
      return "Signed data";
    case "createhmac":
      return "Created HMAC";
    case "encrypt":
      return "Encrypted data";
    case "decrypt":
      return "Decrypted data";
    case "acquirecertificate":
      return "Acquired certificate";
    case "provecertificate":
      return "Proved certificate";
    case "relinquishcertificate":
      return "Released certificate";
    case "revealcounterpartykeylinkage":
    case "revealspecifickeylinkage":
      return "Revealed key linkage";
    case "listoutputs":
      return "Viewed outputs";
    case "relinquishoutput":
      return "Released item";
    case "getbalance":
      return "Viewed balance";
    case "listactions":
      return "Viewed activity history";
    case "listcertificates":
      return "Viewed certificates";
    case "discoverbyidentitykey":
    case "discoverbyattributes":
      return "Discovered identity certificates";
    case "createmarketpurchaseintent":
      return "Signed purchase intent";
    case "createcancelmarketlistingadvert":
      return "Cancelled market listing";
    case "createdirectoffer":
      return "Created direct offer";
    case "buydirectoffer":
      return "Bought direct offer";
    case "canceldirectoffer":
      return "Cancelled direct offer";
    case "collectdirectofferproceeds":
      return "Collected direct offer proceeds";
    case "completehandcashimport":
      return "Imported HandCash legacy keys";
    case "claimcloudhandle":
      return "Claimed handle";
    case "clearclaimedcloudhandle":
      return "Cleared claimed handle";
    case "issuehandle":
      return "Issued handle certificate";
    case "createadminidentityproof":
      return "Opened transaction operations";
    case "payment request":
      return "Payment request";
    case "wltc-proven":
      return "Verified wLTC";
    case "bnt-transfer":
      return "Transferred token";
    case "swap":
      return "Swap";
    case "index-install":
      return "Installed catalog";
    case "index-sync":
      return "Synced catalog";
    default:
      return trimmed && trimmed.toLowerCase() !== "event" ? trimmed : "Activity";
  }
}

/** Human title for an activity row (payment, collectable, or event). */
export function activityEntryTitle(entry: ActivityEntry): string {
  if (entry.status === "failed") {
    if (entry.method === UTXO_HEAL_METHOD) return "Balance heal failed";
    if (isBurnActivity(entry)) {
      return entry.item?.name ? `${entry.item.name} not burned` : "Burn failed";
    }
    if (entry.method === "market-list") {
      return entry.item?.name
        ? `${entry.item.name} listing failed`
        : "Listing failed";
    }
    if (entry.method === "market-cancel") {
      return entry.item?.name
        ? `${entry.item.name} cancel failed`
        : "Cancel listing failed";
    }
    if (entry.item?.name) return `${entry.item.name} not sent`;
    if (entry.kind === "event") return `${entry.note?.trim() || "Request"} failed`;
    return "Send failed";
  }
  if (
    entry.status === "pending" &&
    (entry.kind === "spent" ||
      entry.method === "market-list" ||
      entry.method === "market-cancel")
  ) {
    if (isBurnActivity(entry)) {
      return entry.item?.name ? `Burning ${entry.item.name}…` : "Burning…";
    }
    if (entry.method === "market-list") {
      return entry.item?.name ? `Listing ${entry.item.name}…` : "Listing…";
    }
    if (entry.method === "market-cancel") {
      return entry.item?.name
        ? `Cancelling ${entry.item.name}…`
        : "Cancelling…";
    }
    if (entry.item?.name) return `Sending ${entry.item.name}…`;
    // While it runs, the row is named by what was approved; the state slot
    // carries the phase, so the title never repeats it.
    const approved = entry.note?.trim();
    if (approved) return approved;
    return entry.txid ? "Unconfirmed" : "Sending…";
  }
  if (entry.status === "pending" && entry.kind === "earned") {
    if (entry.item?.name) return `Receiving ${entry.item.name}…`;
    return entry.txid ? "Unconfirmed" : "Receiving…";
  }
  if (entry.status === "pending" && entry.kind === "event") {
    if (entry.method === UTXO_HEAL_METHOD) return "Healing balance…";
    if (entry.method === "index-install") {
      return entry.item?.name
        ? `Installing ${entry.item.name}…`
        : "Installing catalog…";
    }
    if (entry.method === "index-sync") {
      return entry.item?.name
        ? `Syncing ${entry.item.name}…`
        : "Syncing catalog…";
    }
  }
  if (entry.kind === "event") {
    if (entry.method === UTXO_HEAL_METHOD) {
      if (entry.sats > 0) {
        return `Recovered ${entry.sats.toLocaleString()} sats`;
      }
      return entry.note?.trim() || "Balance heal complete";
    }
    if (
      entry.method === "market-list" &&
      entry.item?.name?.trim() &&
      entry.item.name !== "Collectable"
    ) {
      const price = entry.note?.match(/for ([\d,]+) sats/)?.[1];
      return price
        ? `Listed ${entry.item.name} for ${price} sats`
        : `Listed ${entry.item.name}`;
    }
    // The deposit's amount and confirmations ride the amount and state slots.
    if (entry.method === "wltc-credit") return "Litecoin deposit";
    const note = entry.note?.trim() ?? "";
    if (note && !GENERIC_EVENT_NOTES.has(note.toLowerCase())) {
      return note;
    }
    return eventFallbackTitle(entry.method, entry.origin);
  }
  if (entry.item?.tokenId || isTokenActivity(entry)) {
    const name = entry.item?.name?.trim() || "Token";
    const qty = activityTokenQuantity(entry.item);
    const withQty = qty ? `${qty} ${name}` : name;
    if (entry.method === "wltc-credit") return qty ? `Deposited ${qty} LTC` : "Litecoin deposit";
    if (entry.method === "wltc-withdraw") return qty ? `Withdrew ${qty} LTC` : "Litecoin withdrawal";
    if (isMintTokenActivity(entry)) return `Minted ${withQty}`;
    if (isBurnActivity(entry)) return `Burned ${withQty}`;
    if (entry.method === "market-purchase-receive") return `Bought ${withQty}`;
    if (entry.method === "market-sale") return `Sold ${withQty}`;
    if (entry.method === "market-list") return `Listed ${withQty}`;
    if (entry.kind === "spent" || entry.method === "send-token") {
      return `Sent ${withQty}`;
    }
    return `Received ${withQty}`;
  }
  if (entry.item?.name) {
    const name = entry.item.name;
    if (isMintCollectableActivity(entry)) return `Minted ${name}`;
    if (isBurnActivity(entry)) return `Burned ${name}`;
    if (entry.method === "market-sale") return `Sold ${name}`;
    if (entry.method === "market-purchase-receive") return `Bought ${name}`;
    if (entry.note === IMPORTED_COLLECTABLE_NOTE) return `Imported ${name}`;
    if (entry.origin === WALLET_ACTIVITY_ORIGIN) {
      return entry.kind === "spent" ? `Sent ${name}` : `Received ${name}`;
    }
    return (
      entry.note?.trim() ||
      (entry.kind === "spent" ? `Sent ${name}` : `Received ${name}`)
    );
  }
  if (entry.method === "send-collectable" && entry.note?.trim()) {
    return entry.note.trim();
  }
  if (entry.origin === WALLET_ACTIVITY_ORIGIN) {
    const recipient = activityRecipientLabel(entry);
    if (recipient) {
      return entry.kind === "spent"
        ? `Sent to ${recipient}`
        : `Received from ${recipient}`;
    }
    return entry.kind === "spent" ? "Sent coins" : "Received coins";
  }
  const name = appDisplayName(entry.origin);
  if (entry.kind === "spent") return entry.note?.trim() || `Paid ${name}`;
  return entry.note?.trim() || `From ${name}`;
}

function newestVisible(rows: ActivityEntry[], limit: number): ActivityEntry[] {
  const now = Date.now();
  const entries = rows.filter(
    (entry) =>
      !isArchivedActivity(entry) && !isStaleApprovalPlaceholder(entry, now)
  );
  entries.sort((a, b) => b.at - a.at);
  return entries.slice(0, Math.max(1, limit));
}

/**
 * Newest-first stored rows (excludes archived rows).
 *
 * Wallet logic reads this: rebroadcast, peer re-delivery and item verification
 * act on rows this wallet wrote, never on ones projected from the ledger.
 */
export function listRecentActivity(limit = 40): ActivityEntry[] {
  return newestVisible(readAll(), limit);
}

/** The ledger's share of the projection; one write to the store rarely changes it. */
type LedgerPart = {
  ledger: readonly ActivityEntry[];
  jobGeneration: number;
  hidden: ReadonlySet<ActivityEntry>;
  /** Ledger rows no stored row tells, bare import legs folded under their job. */
  folded: ActivityEntry[];
  /** `folded` newest first, sorted on the first feed read. */
  newest: ActivityEntry[] | null;
};

let projection: {
  stored: ActivityEntry[];
  ledger: readonly ActivityEntry[];
  rows: ActivityEntry[];
  part: LedgerPart;
} | null = null;

const ledgerByTxid = new WeakMap<readonly ActivityEntry[], Map<string, ActivityEntry[]>>();

function ledgerRowsByTxid(ledger: readonly ActivityEntry[]): Map<string, ActivityEntry[]> {
  let byTxid = ledgerByTxid.get(ledger);
  if (byTxid) return byTxid;
  byTxid = new Map();
  for (const row of ledger) {
    const txid = row.txid!.toLowerCase();
    const rows = byTxid.get(txid);
    if (rows) rows.push(row);
    else byTxid.set(txid, [row]);
  }
  ledgerByTxid.set(ledger, byTxid);
  return byTxid;
}

/**
 * Ledger rows a stored row tells, or whose transaction is a suppressed ghost.
 * Only rows sharing a txid with one of those can be hidden, so this reads those
 * txids rather than testing every row of a long history on each write.
 */
function hiddenLedgerRows(
  stored: readonly ActivityEntry[],
  ledger: readonly ActivityEntry[]
): Set<ActivityEntry> {
  const byTxid = ledgerRowsByTxid(ledger);
  const coverage = storedLedgerCoverage(stored, ledgerIndexOf(ledger));
  const hidden = new Set<ActivityEntry>();
  for (const txid of coverage.rowsByTxid.keys()) {
    for (const row of byTxid.get(txid) ?? []) if (coverage.covers(row)) hidden.add(row);
  }
  for (const txid of suppressedGhostTxids()) {
    for (const row of byTxid.get(txid) ?? []) hidden.add(row);
  }
  return hidden;
}

function sameMembers<T>(a: ReadonlySet<T>, b: ReadonlySet<T>): boolean {
  if (a.size !== b.size) return false;
  for (const x of a) if (!b.has(x)) return false;
  return true;
}

function projectLedger(
  stored: readonly ActivityEntry[],
  ledger: readonly ActivityEntry[]
): LedgerPart {
  const hidden = hiddenLedgerRows(stored, ledger);
  const jobGeneration = jobIndexGeneration();
  const prev = projection?.part;
  if (
    prev &&
    prev.ledger === ledger &&
    prev.jobGeneration === jobGeneration &&
    sameMembers(prev.hidden, hidden)
  ) {
    return prev;
  }
  const shown = hidden.size === 0 ? ledger : ledger.filter((row) => !hidden.has(row));
  return {
    ledger,
    jobGeneration,
    hidden,
    folded: shown.length > 0 ? foldBareImportLegs(shown) : [],
    newest: null,
  };
}

/** Migrate transactions further apart than this were separate import runs. */
const IMPORT_RUN_GAP_MS = 15 * 60_000;

/**
 * Item legs of import migrates whose stored rows are gone (trimmed, or never
 * written by an older build), told as imports and folded under their job. The
 * job index names the run; a migrate it never saw joins the run of the migrate
 * before it unless they are an import gap apart.
 */
function foldBareImportLegs(rows: readonly ActivityEntry[]): ActivityEntry[] {
  const legs = rows
    .filter((row) => row.item && row.kind === "earned" && isItemMigrateTxDescription(row.note))
    .sort((a, b) => a.at - b.at);
  if (legs.length === 0) return [...rows];
  const groupOf = new Map<string, string>();
  let run: string | null = null;
  let lastAt = Number.NEGATIVE_INFINITY;
  for (const leg of legs) {
    const txid = leg.txid!;
    if (groupOf.has(txid)) continue;
    const job = jobOfTxid(txid);
    if (job) {
      groupOf.set(txid, job);
    } else {
      if (!run || leg.at - lastAt > IMPORT_RUN_GAP_MS) {
        run = `${JOB_GROUP_PREFIX}item-import:ledger-${leg.at.toString(36)}`;
      }
      groupOf.set(txid, run);
    }
    lastAt = leg.at;
  }
  return rows.map((row) => {
    const group = row.item && row.kind === "earned" ? groupOf.get(row.txid!) : undefined;
    return group ? foldedImportLeg(row, group) : row;
  });
}

const foldedLegs = new WeakMap<ActivityEntry, ActivityEntry>();

/** The same folded object for the same leg and job, so rows that did not change keep their identity. */
function foldedImportLeg(row: ActivityEntry, group: string): ActivityEntry {
  const hit = foldedLegs.get(row);
  if (hit?.sendGroupId === group) return hit;
  const folded = { ...row, note: IMPORTED_COLLECTABLE_NOTE, sendGroupId: group };
  foldedLegs.set(row, folded);
  return folded;
}

/**
 * Stored rows plus every settled ledger row no stored row covers. Archived
 * rows cover too — that is how a ledger row is hidden.
 */
function projectedActivity(): ActivityEntry[] {
  const stored = readAll();
  const ledger = ledgerActivitySnapshot();
  if (ledger.length === 0) return stored;
  if (projection?.stored === stored && projection.ledger === ledger) {
    return projection.rows;
  }
  const part = projectLedger(stored, ledger);
  const rows = part.folded.length > 0 ? [...stored, ...part.folded] : stored;
  projection = { stored, ledger, rows, part };
  return rows;
}

const byNewest = (a: ActivityEntry, b: ActivityEntry) => b.at - a.at;

/**
 * {@link newestVisible} over the projection without re-sorting the ledger:
 * its folded rows are sorted once per ledger part and merged with the sorted
 * store. Ties go to the stored row, exactly as one stable sort of
 * `[...stored, ...folded]` orders them.
 */
function newestVisibleProjection(): ActivityEntry[] {
  const rows = projectedActivity();
  const p = projection;
  if (!p || p.rows !== rows || p.part.folded.length === 0) {
    return newestVisible(rows, Number.MAX_SAFE_INTEGER);
  }
  const now = Date.now();
  const visible = (entry: ActivityEntry) =>
    !isArchivedActivity(entry) && !isStaleApprovalPlaceholder(entry, now);
  const stored = p.stored.filter(visible).sort(byNewest);
  const ledger = (p.part.newest ??= [...p.part.folded].sort(byNewest));
  const out: ActivityEntry[] = [];
  let i = 0;
  let j = 0;
  while (i < stored.length || j < ledger.length) {
    if (j >= ledger.length || (i < stored.length && stored[i]!.at >= ledger[j]!.at)) {
      out.push(stored[i++]!);
      continue;
    }
    const row = ledger[j++]!;
    if (visible(row)) out.push(row);
  }
  return out;
}

/**
 * Newest-first history for display: stored rows over the wallet's ledger.
 *
 * `limit` counts what the feed shows, and a wallet job shows as one record
 * however many legs it folds. Counting raw rows let one import of thousands
 * of items fill the whole window, and every older record fell out of the feed.
 * A job inside the window keeps every leg, so its record counts them all.
 */
export function listActivityFeed(limit = 40): ActivityEntry[] {
  const rows = newestVisibleProjection();
  const units = new Set<string>();
  const jobs = new Set<string>();
  const cap = Math.max(1, limit);
  for (const row of rows) {
    const group = row.sendGroupId?.trim() ?? "";
    const unit = group.startsWith(JOB_GROUP_PREFIX) ? group : row.id;
    if (units.has(unit)) continue;
    if (units.size >= cap) break;
    units.add(unit);
    if (unit === group) jobs.add(group);
  }
  return rows.filter((row) => {
    const group = row.sendGroupId?.trim() ?? "";
    return jobs.has(group) || units.has(row.id);
  });
}

export function getActivityById(id: string): ActivityEntry | null {
  const stored = readAll().find((e) => e.id === id);
  if (stored) return stored;
  const ledger = ledgerActivityById(id);
  if (!ledger) return null;
  const shown = projectedActivity().find((row) => row.id === id);
  if (shown) return shown;
  // An annotation can replace a ledger-only row while its details are open.
  // Keep that navigation ID and resolve the matching leg, never a sibling.
  const rows = readAll().filter((row) => row.txid?.toLowerCase() === ledger.txid && row.kind === ledger.kind);
  const outpoint = normalOutpoint(ledger.item?.outpoint);
  const annotation = outpoint
    ? rows.find((row) => normalOutpoint(row.item?.outpoint) === outpoint) ??
      rows.find((row) => activityRowIsItem(row) && !ledgerIndexOf(ledgerActivitySnapshot()).items.get(ledger.txid!)?.has(normalOutpoint(row.item?.outpoint) ?? ''))
    : rows.find((row) => !activityRowIsItem(row));
  return annotation ? { ...annotation, id: ledger.id } : null;
}

/** Export full local activity (storage-capped) for history backup. */
export function exportAllActivity(owner?: BoundAccountKeyScope): ActivityEntry[] {
  return [...readAll(owner)];
}

function activityMergeKey(entry: ActivityEntry): string | null {
  if (!entry.txid || !ACTIVITY_KINDS.has(entry.kind)) return null;
  const op = entry.item?.outpoint?.trim().toLowerCase().replace("_", ".");
  if (op) return `${entry.txid.toLowerCase()}:${entry.kind}:item:${op}`;
  if (activityRowIsItem(entry)) {
    return `${entry.txid.toLowerCase()}:${entry.kind}:item`;
  }
  return `${entry.txid.toLowerCase()}:${entry.kind}:bsv`;
}

/** Merge remote activity into local history (idempotent by id / txid+kind[+outpoint]). */
export function mergeActivityEntries(incoming: ActivityEntry[], owner?: BoundAccountKeyScope): number {
  const local = readAll(owner);
  const byId = new Map(local.map((e) => [e.id, e]));
  const byTxKind = new Map(
    local
      .map((e) => {
        const key = activityMergeKey(e);
        return key ? ([key, e] as const) : null;
      })
      .filter((row): row is readonly [string, ActivityEntry] => row != null)
  );
  let added = 0;
  for (const entry of incoming) {
    if (!entry?.id) continue;
    if (byId.has(entry.id)) continue;
    const txKind = activityMergeKey(entry);
    if (txKind && byTxKind.has(txKind)) continue;
    byId.set(entry.id, entry);
    if (txKind) byTxKind.set(txKind, entry);
    added += 1;
  }
  if (added === 0) return 0;
  writeAll([...byId.values()].sort((a, b) => a.at - b.at), owner);
  return added;
}

/** Sum satoshis from common BRC-100 payment payloads. */
export function extractSatsFromArgs(method: string, args: unknown): number {
  if (!args || typeof args !== "object") return 0;
  const body = args as Record<string, unknown>;

  if (
    method === "createAction" ||
    method === "internalizeAction" ||
    method === "signAction"
  ) {
    const outputs = Array.isArray(body.outputs) ? body.outputs : [];
    let total = 0;
    for (const raw of outputs) {
      if (!raw || typeof raw !== "object") continue;
      const sats = (raw as { satoshis?: unknown }).satoshis;
      if (typeof sats === "number" && Number.isFinite(sats))
        total += Math.max(0, sats);
    }
    if (total > 0) return Math.trunc(total);
  }

  if (typeof body.satoshis === "number" && Number.isFinite(body.satoshis)) {
    return Math.max(0, Math.trunc(body.satoshis));
  }
  if (typeof body.amount === "number" && Number.isFinite(body.amount)) {
    // Assume BSV if fractional, sats if large integer.
    const amount = body.amount;
    if (amount > 0 && amount < 1000 && !Number.isInteger(amount)) {
      return Math.round(amount * 1e8);
    }
    return Math.max(0, Math.trunc(amount));
  }
  return 0;
}

/** Prefer the wallet's validated credit value; remittance args usually omit it. */
export function extractInternalizedSats(
  result: unknown,
  args: unknown
): number {
  if (
    result &&
    typeof result === "object" &&
    !Array.isArray(result) &&
    (result as { isMerge?: unknown }).isMerge === true
  ) {
    return 0;
  }
  return (
    extractSatsFromArgs("internalizeAction", result) ||
    extractSatsFromArgs("internalizeAction", args)
  );
}
