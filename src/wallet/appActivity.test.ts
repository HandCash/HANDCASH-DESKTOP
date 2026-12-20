import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const store = new Map<string, string>();
const announceSpendCompleted = vi.hoisted(() => vi.fn());
/** When set, the store refuses writes larger than this many characters. */
const quota = vi.hoisted(() => ({ max: Infinity }));

vi.mock("./durableStorage", () => ({
  durableGetItem: (key: string) => store.get(key) ?? null,
  durableSetItem: (key: string, value: string) => {
    if (value.length > quota.max) return false;
    store.set(key, value);
    return true;
  },
}));

vi.mock("./spendAnnounce", () => ({
  announceSpendCompleted,
}));

import {
  activityDetailLabel,
  activityEntryKey,
  activityEntryContinues,
  activityEntryTitle,
  activityNavLabel,
  activityRecipientLabel,
  formatActivityRecipientDisplay,
  clearAppActivity,
  hasSettledActivityTxid,
  isEventActivity,
  isItemActivity,
  isPendingActivity,
  listRecentActivity,
  recordAppActivity,
  noteInboundReceiveComplete,
  noteInboundReceivePending,
  noteOutboundSendComplete,
  noteOutboundSendPending,
  clearOutboundSendPending,
  noteOutboundSendBroadcastFailed,
  failOutboundSendPending,
  reviveFailedOutboundByTxid,
  isFailedActivity,
  activityFailureReason,
  activityFailureLabel,
  archiveOversizedBulkSendDebris,
  expireStaleInboundPending,
  expireStaleOutboundPending,
  nextPendingExpiryAt,
  watchActivityExpiry,
  pruneMissingOnChainActivity,
  removeActivityById,
  removeFailedActivity,
  exportAllActivity,
  mergeActivityEntries,
  listArchivedActivity,
  countFailedActivity,
  recordWalletEvent,
  isFailedMarketListingActivity,
  removeActivityForTxids,
  batchActivityWrites,
  reconcilePendingActivityWithHeldItems,
  reconcilePendingItemActivityWithSpentOutpoints,
  sameActivityRow,
  upsertAppActivity,
  ACTIVITY_DURABLE_MAX_BYTES,
  WALLET_ACTIVITY_ORIGIN,
  type ActivityEntry,
} from "./appActivity";
import {
  __resetGhostTxSuppressForTests,
  isGhostTxSuppressed,
  rememberGhostTx,
} from "./ghostTxSuppress";
import {
  __resetArcadeSubmitGuardForTests,
  rememberArcadeSubmitContact,
} from "./arcadeSubmitGuard";

function entry(partial: Partial<ActivityEntry>): ActivityEntry {
  return {
    id: "1",
    origin: "handcash",
    kind: "spent",
    sats: 1,
    at: 1,
    method: "send",
    ...partial,
  };
}

describe("sameActivityRow", () => {
  it("holds a re-read of an unchanged row interchangeable", () => {
    // Every activity write rebuilds row objects. A screen that keys an effect on
    // the object then re-runs on unrelated writes — and when that effect writes
    // to Activity itself, the two chase each other into a React update loop.
    expect(sameActivityRow(entry({ txid: "a" }), entry({ txid: "a" }))).toBe(
      true
    );
  });

  it("sees the changes a screen decides on", () => {
    const base = entry({ txid: "a", status: "pending" });
    expect(sameActivityRow(base, entry({ txid: "a", status: "failed" }))).toBe(
      false
    );
    expect(sameActivityRow(base, entry({ txid: "b", status: "pending" }))).toBe(
      false
    );
    expect(
      sameActivityRow(
        base,
        entry({ txid: "a", status: "pending", archivedAt: 5 })
      )
    ).toBe(false);
  });

  it("never calls a missing row the same as a present one", () => {
    expect(sameActivityRow(null, null)).toBe(true);
    expect(sameActivityRow(null, entry({}))).toBe(false);
  });
});

describe("activityEntryTitle", () => {
  it("calls an unsigned attempt Sending and a networked body Unconfirmed", () => {
    expect(
      activityEntryTitle(
        entry({ kind: "spent", method: "send", status: "pending" }),
      ),
    ).toBe("Sending…");
    expect(
      activityEntryTitle(
        entry({
          kind: "spent",
          method: "send",
          status: "pending",
          txid: "ab".repeat(32),
        }),
      ),
    ).toBe("Unconfirmed");
    expect(
      activityEntryTitle(
        entry({ kind: "earned", method: "receive", status: "pending" }),
      ),
    ).toBe("Receiving…");
  });

  it("names a removed market item as sold instead of sent", () => {
    expect(
      activityEntryTitle(
        entry({
          kind: "spent",
          method: "market-sale",
          item: {
            name: "KING",
            origin: `${"ab".repeat(32)}_0`,
            outpoint: `${"cd".repeat(32)}.0`,
          },
        })
      )
    ).toBe("Sold KING");
  });

  it("shows a friendly recipient instead of a raw identity key", () => {
    const row = entry({
      kind: "spent",
      method: "send",
      note: `Sent to me (${"0".repeat(64)})`,
      retry: {
        kind: "send-bsv",
        toAddress: "1BvBMSEYstWetqTFn5Au4m4GFg7xJaNVN2",
        satoshis: 1000,
        friendLabel: "me",
      },
    });
    expect(activityRecipientLabel(row)).toBe("myself");
    expect(activityEntryTitle(row)).toBe("Sent to myself");
  });

  it("labels mint tips with quantity, distinct from send/receive", () => {
    expect(
      activityEntryTitle(
        entry({
          kind: "earned",
          method: "mint-collectable",
          note: "Minted Reference Robot",
          item: {
            name: "Reference Robot",
            origin: `${"ab".repeat(32)}_0`,
            outpoint: `${"ab".repeat(32)}.0`,
          },
        })
      )
    ).toBe("Minted Reference Robot");
    expect(
      activityEntryTitle(
        entry({
          kind: "earned",
          method: "mint-token",
          item: {
            name: "DEMO",
            origin: "aa_0",
            tokenId: "aa_0",
            amt: "1000",
            dec: 0,
          },
        })
      )
    ).toBe("Minted 1,000 DEMO");
    expect(
      activityEntryTitle(
        entry({
          kind: "spent",
          method: "send-token",
          item: {
            name: "DEMO",
            origin: "aa_0",
            tokenId: "aa_0",
            amt: "50",
          },
        })
      )
    ).toBe("Sent 50 DEMO");
    expect(
      activityEntryTitle(
        entry({
          kind: "earned",
          method: "receive-token",
          item: {
            name: "DEMO",
            origin: "aa_0",
            tokenId: "aa_0",
            amt: "25",
          },
        })
      )
    ).toBe("Received 25 DEMO");
  });
});

describe("formatActivityRecipientDisplay", () => {
  it("drops parenthesized identity keys when a label is present", () => {
    expect(
      formatActivityRecipientDisplay({
        friendLabel: "Alice",
        to: "0".repeat(64),
      })
    ).toBe("Alice");
    expect(
      formatActivityRecipientDisplay({
        friendLabel: "me",
        to: "1BvBMSEYstWetqTFn5Au4m4GFg7xJaNVN2",
      })
    ).toBe("myself");
  });
});

describe("activityDetailLabel", () => {
  it("labels collectable rows as Transaction", () => {
    const row = entry({
      method: "send-collectable",
      item: { name: "Badge", origin: "aa_0", outpoint: "bb.0" },
    });
    expect(isItemActivity(row)).toBe(true);
    expect(activityDetailLabel(row)).toBe("Transaction");
  });

  it("labels app money rows as Payment", () => {
    expect(
      activityDetailLabel(
        entry({
          origin: "https://market.example",
          method: "createAction",
          sats: 1000,
        })
      )
    ).toBe("Payment");
  });

  it("labels wallet BSV sends as Transaction", () => {
    expect(activityDetailLabel(entry({ method: "send", sats: 5000 }))).toBe(
      "Transaction"
    );
  });

  it("labels permission / friend rows as Activity", () => {
    const row = entry({
      kind: "event",
      sats: 0,
      method: "connect",
      note: "Connected market.example",
      origin: "market.example",
    });
    expect(isEventActivity(row)).toBe(true);
    expect(activityDetailLabel(row)).toBe("Activity");
    expect(activityEntryTitle(row)).toBe("Connected market.example");
    expect(activityNavLabel(row)).toBe("Connected market.example");
  });

  it("does not repeat Activity in the nav crumb for an approval", () => {
    const row = entry({
      kind: "event",
      sats: 0,
      method: "approve",
      note: "List item for sale",
      origin: "brc-cloud.bcryderman.workers.dev",
    });
    expect(activityNavLabel(row)).toBe("List item for sale");
  });

  it("replaces missing or generic event notes with human-readable titles", () => {
    expect(
      activityEntryTitle(
        entry({ kind: "event", sats: 0, method: "connect", note: "", origin: "https://market.example" }),
      ),
    ).toBe("Connected Market");
    expect(
      activityEntryTitle(
        entry({ kind: "event", sats: 0, method: "proveCertificate", note: "Action", origin: "market.example" }),
      ),
    ).toBe("Proved certificate");
    expect(
      activityEntryTitle(
        entry({ kind: "event", sats: 0, method: "createSignature", note: "Allowed", origin: "market.example" }),
      ),
    ).toBe("Signed data");
    expect(
      activityEntryTitle(
        entry({ kind: "event", sats: 0, method: "device-added", note: "", origin: "wallet" }),
      ),
    ).toBe("Added device");
  });
});

describe("activityEntryKey", () => {
  it("is the same for one transaction recorded twice", () => {
    // A restored history replica re-records the row with a fresh clock-minted id.
    // Keying the seen record on `id` is what made the top row flash on every visit.
    const local = entry({ id: "1770000000000-ab12", txid: "AA", at: 10 });
    const restored = entry({ id: "1780000000000-cd34", txid: "aa", at: 10 });

    expect(activityEntryKey(restored)).toBe(activityEntryKey(local));
  });

  it("separates the send and the receive of the same transaction", () => {
    const sent = entry({ txid: "aa", kind: "spent" });
    const earned = entry({ txid: "aa", kind: "earned" });

    expect(activityEntryKey(sent)).not.toBe(activityEntryKey(earned));
  });

  it("keys an item row with no txid on the tip and its own row id", () => {
    const row = entry({
      id: "attempt-1",
      item: { name: "Fox", origin: "aa_0", outpoint: "BB.0" },
    });
    expect(activityEntryKey(row)).toBe("item:bb.0:spent:attempt-1");
  });

  it("separates two attempts on the same tip that never produced a txid", () => {
    // Both died before signing, so neither has a txid to tell them apart. They
    // are still two rows, and React needs two keys.
    const item = { name: "Fox", origin: "aa_0", outpoint: "BB.0" };
    const first = entry({ id: "attempt-1", item, status: "failed" });
    const second = entry({ id: "attempt-2", item, status: "failed" });

    expect(activityEntryKey(first)).not.toBe(activityEntryKey(second));
  });

  it("separates two send attempts that spent the same tip", () => {
    // A send the payee never broadcast returns the tip; sending it again leaves
    // two spent rows on one outpoint. Sharing a key made React drop one.
    const item = { name: "Fox", origin: "aa_0", outpoint: "bb.0" };
    const first = entry({ txid: "cc", item });
    const second = entry({ txid: "dd", item });

    expect(activityEntryKey(first)).not.toBe(activityEntryKey(second));
  });

  it("still matches an item row re-recorded from restored history", () => {
    const item = { name: "Fox", origin: "aa_0", outpoint: "BB.0" };
    const local = entry({ id: "1770000000000-ab12", txid: "CC", item });
    const restored = entry({ id: "1780000000000-cd34", txid: "cc", item });

    expect(activityEntryKey(restored)).toBe(activityEntryKey(local));
  });

  it("keys a local-only row on its timestamp", () => {
    expect(activityEntryKey(entry({ at: 42, sats: 7 }))).toBe("at:42:spent:7");
  });

  it("keys the live outbound row as the in-flight pending for that tip", () => {
    const live = entry({
      id: "live-outbound-send",
      pendingId: "live-outbound-send",
      status: "pending",
      at: 99,
      item: { name: "Fox", origin: "aa_0", outpoint: "bb.0" },
    });
    const later = { ...live, at: 100 };
    expect(activityEntryKey(live)).toBe("item:bb.0:spent:pending");
    expect(activityEntryKey(later)).toBe(activityEntryKey(live));
  });
});

describe("activityEntryContinues", () => {
  it("treats live outbound and the durable Sending… row as one feed node", () => {
    const item = { name: "Fox", origin: "aa_0", outpoint: "bb.0" };
    const live = entry({
      id: "live-outbound-send",
      pendingId: "live-outbound-send",
      status: "pending",
      item,
    });
    const durable = entry({
      id: "send-1",
      pendingId: "send-1",
      status: "pending",
      item,
    });
    expect(activityEntryContinues(live, durable)).toBe(true);
  });

  it("treats a verifying receive and the settled row as one feed node", () => {
    const txid = "aa".repeat(32);
    const pending = entry({
      kind: "earned",
      method: "receive-collectable",
      status: "pending",
      txid,
      item: { name: "Fox", origin: `${txid}_pending` },
    });
    const settled = entry({
      id: pending.id,
      kind: "earned",
      method: "receive-collectable",
      txid,
      item: { name: "Fox", origin: `${txid}_0`, outpoint: `${txid}.0` },
    });
    expect(activityEntryContinues(pending, settled)).toBe(true);
  });

  it("keeps two spends of the same tip on different txs apart", () => {
    const item = { name: "Fox", origin: "aa_0", outpoint: "bb.0" };
    const first = entry({ id: "a", txid: "cc", item });
    const second = entry({ id: "b", txid: "dd", item });
    expect(activityEntryContinues(first, second)).toBe(false);
  });
});

describe("inbound receive activity", () => {
  const TX = "a".repeat(64);

  beforeEach(() => {
    store.clear();
    announceSpendCompleted.mockReset();
    clearAppActivity();
    __resetGhostTxSuppressForTests();
    __resetArcadeSubmitGuardForTests();
  });

  it("keeps a self-issued collectable labelled Minted after ingest sees it", () => {
    const item = {
      name: "Reference Robot",
      origin: `${TX}_0`,
      outpoint: `${TX}.0`,
    };
    upsertAppActivity({
      origin: "demo.example",
      kind: "earned",
      sats: 1,
      method: "mint-collectable",
      note: "Minted Reference Robot",
      txid: TX,
      item,
    });
    upsertAppActivity({
      origin: WALLET_ACTIVITY_ORIGIN,
      kind: "earned",
      sats: 1,
      method: "receive-collectable",
      note: "Received Reference Robot",
      txid: TX,
      item,
    });

    const rows = listRecentActivity(10);
    expect(rows).toHaveLength(1);
    expect(rows[0]?.method).toBe("mint-collectable");
    expect(activityEntryTitle(rows[0]!)).toBe("Minted Reference Robot");
  });

  it("archives legacy oversized unsigned bulk-send debris only", () => {
    for (let i = 0; i < 3; i += 1) {
      upsertAppActivity({
        origin: WALLET_ACTIVITY_ORIGIN,
        kind: "spent",
        sats: 1,
        method: "send-collectable",
        status: "failed",
        sendGroupId: "legacy-700",
        pendingId: `legacy-${i}`,
        item: {
          name: `Fox ${i}`,
          origin: `${TX}_${i}`,
          outpoint: `${TX}.${i}`,
        },
      });
    }
    expect(archiveOversizedBulkSendDebris(2)).toBe(3);
    expect(listRecentActivity(10)).toEqual([]);
    expect(listArchivedActivity()).toHaveLength(3);
  });

  it("bounds rich Activity history before origin storage reaches quota", () => {
    const rows = Array.from({ length: 180 }, (_, i) =>
      entry({
        id: `rich-${i}`,
        at: i,
        txid: i.toString(16).padStart(64, "0"),
        note: `row ${i} ${"x".repeat(4_000)}`,
      })
    );

    mergeActivityEntries(rows);

    const raw = store.get("handcash.brc100.appActivity");
    expect(raw).toBeDefined();
    expect(raw!.length).toBeLessThanOrEqual(ACTIVITY_DURABLE_MAX_BYTES);
    const ids = exportAllActivity().map((row) => row.id);
    expect(ids).toContain("rich-179");
    expect(ids).not.toContain("rich-0");
  });

  it("never lets inlined item art push history out of storage", () => {
    const art = `data:image/png;base64,${"A".repeat(26_000)}`;
    const rows = Array.from({ length: 90 }, (_, i) =>
      entry({
        id: `row-${i}`,
        at: i,
        txid: i.toString(16).padStart(64, "0"),
        ...(i % 4 === 0
          ? { item: { name: `Fox ${i}`, origin: `${TX}_${i}`, outpoint: `${TX}.${i}`, imageUrl: art } }
          : {}),
      })
    );

    mergeActivityEntries(rows);

    const kept = exportAllActivity();
    expect(kept).toHaveLength(90);
    expect(kept.find((row) => row.id === "row-0")?.item).toEqual({
      name: "Fox 0",
      origin: `${TX}_0`,
      outpoint: `${TX}.0`,
    });
    expect(store.get("handcash.brc100.appActivity")!).not.toContain("data:image");
  });

  it("shows a verifying payment in Activity before internalize finishes", () => {
    noteInboundReceivePending({ txid: TX, sats: 12_345 });
    const rows = listRecentActivity(10);
    expect(rows).toHaveLength(1);
    expect(rows[0]).toMatchObject({
      kind: "earned",
      method: "receive",
      sats: 12345,
      txid: TX,
      status: "pending",
    });
    expect(isPendingActivity(rows[0]!)).toBe(true);
    expect(hasSettledActivityTxid(TX, "earned", { item: false })).toBe(false);
  });

  it("promotes the same row when ingest settles (no duplicate)", () => {
    noteInboundReceivePending({ txid: TX, sats: 100 });
    noteInboundReceiveComplete({ txid: TX, sats: 100 });
    const rows = listRecentActivity(10).filter((e) => e.txid === TX);
    expect(rows).toHaveLength(1);
    expect(rows[0]?.status).toBeUndefined();
    expect(rows[0]?.sats).toBe(100);
    expect(hasSettledActivityTxid(TX, "earned", { item: false })).toBe(true);
  });

  it("keeps the sender when the receive settles without naming it", () => {
    const sender = `02${"ab".repeat(32)}`;
    noteInboundReceivePending({ txid: TX, sats: 100, from: sender.toUpperCase() });
    noteInboundReceiveComplete({ txid: TX, sats: 100 });
    const [row] = listRecentActivity(10).filter((e) => e.txid === TX);
    expect(row).toMatchObject({ status: undefined, from: sender });
  });

  it("lets a settled receive learn its sender from a replayed hint", () => {
    const sender = `03${"cd".repeat(32)}`;
    noteInboundReceiveComplete({ txid: TX, sats: 100 });
    noteInboundReceivePending({ txid: TX, sats: 100, from: sender });
    noteInboundReceivePending({ txid: TX, sats: 100, from: "not-a-key" });
    const [row] = listRecentActivity(10).filter((e) => e.txid === TX);
    expect(row).toMatchObject({ status: undefined, from: sender });
  });

  it("keeps a settled item receive when the receipt is replayed", () => {
    noteInboundReceiveComplete({ txid: TX, item: true, itemName: "Fox", outpoint: `${TX}.0` });
    const before = store.get("handcash.brc100.appActivity");
    noteInboundReceivePending({ txid: TX, item: true, outpoint: `${TX}.0` });
    noteInboundReceiveComplete({ txid: TX, item: true, outpoint: `${TX}.0` });
    expect(store.get("handcash.brc100.appActivity")).toBe(before);
    const rows = listRecentActivity(10).filter((e) => e.txid === TX);
    expect(rows).toHaveLength(1);
    expect(rows[0]).toMatchObject({ note: "Received Fox", status: undefined });
  });

  it("lets a settled placeholder receive learn its real name", () => {
    noteInboundReceiveComplete({ txid: TX, item: true, outpoint: `${TX}.0` });
    noteInboundReceiveComplete({ txid: TX, item: true, itemName: "Fox", outpoint: `${TX}.0` });
    const [row] = listRecentActivity(10).filter((e) => e.txid === TX);
    expect(row).toMatchObject({ note: "Received Fox", item: { name: "Fox" } });
  });

  it("announces a completed spend, never its pending approval", () => {
    noteOutboundSendPending({
      pendingId: "notify-spend",
      sats: 1000,
      to: "1abc",
    });
    expect(announceSpendCompleted).not.toHaveBeenCalled();

    noteOutboundSendComplete({
      pendingId: "notify-spend",
      txid: TX,
      sats: 1000,
      to: "1abc",
    });
    expect(announceSpendCompleted).toHaveBeenCalledOnce();
    expect(announceSpendCompleted).toHaveBeenCalledWith(
      expect.objectContaining({
        txid: TX,
        sats: 1000,
        method: "send",
      })
    );
  });

  it("keeps item and BSV receives on the same txid as separate rows", () => {
    noteInboundReceivePending({ txid: TX, sats: 5000 });
    noteInboundReceivePending({
      txid: TX,
      item: true,
      itemName: "Fox",
    });
    noteInboundReceiveComplete({ txid: TX, sats: 5000 });
    noteInboundReceiveComplete({
      txid: TX,
      item: true,
      itemName: "Fox",
      outpoint: `${TX}.0`,
    });
    const rows = listRecentActivity(10).filter((e) => e.txid === TX);
    expect(rows).toHaveLength(2);
    expect(rows.some((e) => e.method === "receive" && !e.item)).toBe(true);
    expect(
      rows.some(
        (e) => e.method === "receive-collectable" && e.item?.name === "Fox"
      )
    ).toBe(true);
  });

  it("keeps two collectables received in the same tx as separate rows", () => {
    noteInboundReceiveComplete({
      txid: TX,
      item: true,
      itemName: "Fox A",
      outpoint: `${TX}.0`,
    });
    noteInboundReceiveComplete({
      txid: TX,
      item: true,
      itemName: "Fox B",
      outpoint: `${TX}.1`,
    });
    const rows = listRecentActivity(10).filter(
      (e) => e.txid === TX && e.method === "receive-collectable"
    );
    expect(rows).toHaveLength(2);
    expect(rows.map((e) => e.item?.outpoint).sort()).toEqual([
      `${TX}.0`,
      `${TX}.1`,
    ]);
  });

  it("does not invent tip .0 when an item receive has no outpoint yet", () => {
    noteInboundReceivePending({
      txid: TX,
      item: true,
      itemName: "Fox",
    });
    const row = listRecentActivity(10).find((e) => e.txid === TX);
    expect(row?.item?.outpoint).toBeUndefined();
    expect(row?.item?.origin).toBe(`${TX}_pending`);
  });

  it("promotes a fungible settle as receive-token with token metadata", () => {
    const token = {
      tokenId: `${"ab".repeat(32)}_0`,
      amount: "125",
      sym: "TST",
      dec: 2,
    };
    noteInboundReceivePending({
      txid: TX,
      item: true,
      itemName: token.sym,
      token,
    });
    noteInboundReceiveComplete({
      txid: TX,
      item: true,
      itemName: token.sym,
      outpoint: `${TX}.0`,
      token,
    });
    const rows = listRecentActivity(10).filter((e) => e.txid === TX);
    expect(rows).toHaveLength(1);
    expect(rows[0]).toMatchObject({
      method: "receive-token",
      note: "Received 1.25 TST",
      status: undefined,
      item: {
        tokenId: token.tokenId,
        amt: "125",
        dec: 2,
        outpoint: `${TX}.0`,
      },
    });
  });

  it("does not rewrite the store when an inbox replay changes nothing", () => {
    noteInboundReceivePending({ txid: TX, sats: 9 });
    const writes = vi.spyOn(store, "set");
    for (let i = 0; i < 5; i += 1) noteInboundReceivePending({ txid: TX, sats: 9 });
    expect(writes).not.toHaveBeenCalled();
    writes.mockRestore();
    expect(isPendingActivity(listRecentActivity(10).find((e) => e.txid === TX)!)).toBe(true);
  });

  it("does not take a settled receive back to verifying", () => {
    noteInboundReceiveComplete({ txid: TX, sats: 9 });
    noteInboundReceivePending({ txid: TX, sats: 9 });
    const row = listRecentActivity(10).find((e) => e.txid === TX);
    expect(row?.status).toBeUndefined();
    expect(isPendingActivity(row!)).toBe(false);
  });

  it("clears stale Verifying when the tip is already held in inventory", () => {
    noteInboundReceivePending({
      txid: TX,
      item: true,
      itemName: "Fox",
      outpoint: `${TX}.0`,
    });
    expect(isPendingActivity(listRecentActivity(10)[0]!)).toBe(true);
    const cleared = reconcilePendingActivityWithHeldItems([
      { outpoint: `${TX}.0`, proven: true, name: "Fox", origin: `${TX}_0` },
    ]);
    expect(cleared).toBe(1);
    expect(isPendingActivity(listRecentActivity(10)[0]!)).toBe(false);
  });

  it("settles Verifying history when the received tip is now proven spent", () => {
    noteInboundReceivePending({
      txid: TX,
      item: true,
      itemName: "Fox",
      outpoint: `${TX}.0`,
    });
    expect(reconcilePendingItemActivityWithSpentOutpoints([`${TX}.0`])).toBe(1);
    expect(isPendingActivity(listRecentActivity(10)[0]!)).toBe(false);
  });

  it("expires stale Verifying receives that never internalized", () => {
    noteInboundReceivePending({
      txid: TX,
      item: true,
      itemName: "Fox",
      outpoint: `${TX}.0`,
    });
    expect(isPendingActivity(listRecentActivity(10)[0]!)).toBe(true);
    expect(expireStaleInboundPending(60_000, Date.now() + 61_000)).toBe(1);
    expect(listRecentActivity(10)).toHaveLength(0);
  });

  it("adds Sending… for a re-send after a settled spend of the same tip", () => {
    noteOutboundSendPending({
      pendingId: "old-send",
      sats: 1,
      to: "1abc",
      item: { name: "Fox", origin: `${TX}_0`, outpoint: `${TX}.0` },
    });
    noteOutboundSendComplete({
      pendingId: "old-send",
      txid: "aa".repeat(32),
      sats: 1,
      to: "1abc",
      item: { name: "Fox", origin: `${TX}_0`, outpoint: `${TX}.0` },
    });
    expect(
      listRecentActivity(10).filter(
        (e) => e.item?.outpoint === `${TX}.0` && e.kind === "spent"
      )
    ).toHaveLength(1);

    noteOutboundSendPending({
      pendingId: "new-send",
      sats: 1,
      to: "1xyz",
      item: { name: "Fox", origin: `${TX}_0`, outpoint: `${TX}.0` },
    });
    const rows = listRecentActivity(10).filter(
      (e) => e.item?.outpoint === `${TX}.0` && e.kind === "spent"
    );
    expect(rows).toHaveLength(2);
    expect(
      rows.some((e) => e.status === "pending" && e.pendingId === "new-send")
    ).toBe(true);
    expect(rows.some((e) => e.status !== "pending" && e.txid)).toBe(true);
  });

  it("discards an intermediate batch attempt without leaving a failed row", () => {
    noteOutboundSendPending({
      pendingId: "batch-probe-1",
      sendGroupId: "batch-probe",
      sats: 1,
      to: "1abc",
      item: { name: "Fox #1", origin: `${TX}_0`, outpoint: `${TX}.0` },
    });
    noteOutboundSendPending({
      pendingId: "batch-probe-2",
      sendGroupId: "batch-probe",
      sats: 1,
      to: "1abc",
      item: { name: "Fox #2", origin: `${TX}_1`, outpoint: `${TX}.1` },
    });

    clearOutboundSendPending("batch-probe-1");
    clearOutboundSendPending("batch-probe-2");

    expect(listRecentActivity(10)).toEqual([]);
    expect(countFailedActivity()).toBe(0);
  });

  it("persists the exact recipient details required to retry an item send", () => {
    noteOutboundSendPending({
      pendingId: "retryable",
      sats: 1,
      to: "1retry",
      friendLabel: "Alice",
      recipientIdentityKey: "02".padEnd(66, "1"),
      item: { name: "Fox", origin: `${TX}_0`, outpoint: `${TX}.0` },
    });
    noteOutboundSendComplete({
      pendingId: "retryable",
      txid: "cc".repeat(32),
      sats: 1,
      to: "1retry",
      friendLabel: "Alice",
      recipientIdentityKey: "02".padEnd(66, "1"),
      item: { name: "Fox", origin: `${TX}_0`, outpoint: `${TX}.0` },
    });

    expect(listRecentActivity(10)[0]?.retry).toEqual({
      kind: "send-collectable",
      outpoint: `${TX}.0`,
      toAddress: "1retry",
      friendLabel: "Alice",
      recipientIdentityKey: "02".padEnd(66, "1"),
    });
  });

  it("archives one local attempt by id without deleting it from storage", () => {
    noteOutboundSendPending({
      pendingId: "delete-me",
      sats: 1,
      to: "1abc",
      item: { name: "Fox", origin: `${TX}_0`, outpoint: `${TX}.0` },
    });
    noteInboundReceiveComplete({ txid: "dd".repeat(32), sats: 10 });
    const attempt = listRecentActivity(10).find(
      (row) => row.pendingId === "delete-me"
    )!;

    expect(removeActivityById(attempt.id)).toBe(true);
    expect(listRecentActivity(10).some((row) => row.id === attempt.id)).toBe(
      false
    );
    expect(listRecentActivity(10)).toHaveLength(1);
    const archived = exportAllActivity().find((row) => row.id === attempt.id);
    expect(archived?.archivedAt).toBeGreaterThan(0);
    expect(listArchivedActivity()).toHaveLength(1);
    expect(removeActivityById(attempt.id)).toBe(false);
  });

  it("archives every failed send, keeping healthy rows", () => {
    for (const id of ["fail-a", "fail-b", "fail-c"]) {
      noteOutboundSendPending({ pendingId: id, sats: 100, to: "1abc" });
      failOutboundSendPending({ pendingId: id, reason: "Broadcast refused" });
    }
    noteOutboundSendPending({ pendingId: "live", sats: 200, to: "1abc" });
    noteInboundReceiveComplete({ txid: "dd".repeat(32), sats: 10 });

    expect(countFailedActivity()).toBe(3);

    expect(removeFailedActivity()).toBe(3);
    expect(countFailedActivity()).toBe(0);
    expect(removeFailedActivity()).toBe(0);
    expect(listArchivedActivity()).toHaveLength(3);

    const rows = listRecentActivity(20);
    expect(rows.some((r) => r.pendingId === "live")).toBe(true);
    expect(rows.some((r) => r.txid === "dd".repeat(32))).toBe(true);
    expect(rows.every((r) => r.status !== "failed")).toBe(true);
  });

  it("rewrites a settled send when background broadcast hard-fails", () => {
    noteOutboundSendPending({ pendingId: "late-fail", sats: 500, to: "1abc" });
    noteOutboundSendComplete({
      pendingId: "late-fail",
      txid: TX,
      sats: 500,
      to: "1abc",
    });
    expect(
      noteOutboundSendBroadcastFailed({
        pendingId: "late-fail",
        txid: TX,
        reason: "Already spent",
      })
    ).toBe(true);
    const row = listRecentActivity(10)[0]!;
    expect(isFailedActivity(row)).toBe(true);
    expect(activityFailureReason(row)).toBe("Already spent");
    expect(row.note).toBe(`Failed: Sent to 1abc`);
  });

  it("marks stale Sending… rows as failed with a reason", () => {
    noteOutboundSendPending({
      pendingId: "stuck",
      sats: 1000,
      to: "1abc",
    });
    expect(isPendingActivity(listRecentActivity(10)[0]!)).toBe(true);
    expect(expireStaleOutboundPending(90_000, Date.now() + 91_000)).toBe(1);
    const row = listRecentActivity(10)[0]!;
    expect(isFailedActivity(row)).toBe(true);
    expect(activityFailureReason(row)).toBe(
      "Send timed out — signing took too long and nothing was broadcast"
    );
    expect(activityFailureLabel(row)).toBe("Send timed out");
    expect(activityEntryTitle(row)).toBe("Send failed");
  });

  it("removes a stale zero-sat approval placeholder with no transaction", () => {
    upsertAppActivity({
      origin: WALLET_ACTIVITY_ORIGIN,
      kind: "spent",
      sats: 0,
      method: "send",
      note: "Signed",
      status: "pending",
      pendingId: "orphan-approval",
    });
    expect(listRecentActivity(10)).toHaveLength(1);
    expect(expireStaleOutboundPending(90_000, Date.now() + 91_000)).toBe(1);
    expect(listRecentActivity(10)).toHaveLength(0);
  });

  it("never projects a stale approval placeholder, even before expiry runs", () => {
    // The feed is what the user sees. Expiry needs a storage write a full store
    // refuses, and it yields while a spend holds priority, so neither can be a
    // precondition for "Approving" leaving the screen.
    mergeActivityEntries([
      entry({
        id: "phantom",
        origin: WALLET_ACTIVITY_ORIGIN,
        sats: 0,
        at: Date.now() - 120_000,
        status: "pending",
        pendingId: "phantom",
      }),
    ]);
    expect(listRecentActivity(10)).toHaveLength(0);
  });

  it("still projects a stale pending spend that names an amount", () => {
    // A priced row is an attempted payment, not an approval placeholder: it has
    // to stay visible so the user learns it failed.
    mergeActivityEntries([
      entry({
        id: "priced",
        origin: WALLET_ACTIVITY_ORIGIN,
        sats: 1000,
        at: Date.now() - 120_000,
        status: "pending",
        pendingId: "priced",
      }),
    ]);
    expect(listRecentActivity(10)).toHaveLength(1);
  });

  it("sweeps an approval placeholder while a spend holds priority", async () => {
    const { leaseSpendPriority, resetWalletCoordinatorForTests } = await import(
      "./walletCoordinator"
    );
    resetWalletCoordinatorForTests();
    const hold = leaseSpendPriority("send-collectable");
    upsertAppActivity({
      origin: WALLET_ACTIVITY_ORIGIN,
      kind: "spent",
      sats: 0,
      method: "send",
      status: "pending",
      pendingId: "orphan-under-spend",
    });
    // Activity writes land while spend priority is held, so a placeholder that
    // only ever gets one tick would otherwise be painted for the whole session.
    expect(expireStaleOutboundPending(90_000, Date.now() + 91_000)).toBe(1);
    expect(listRecentActivity(10)).toHaveLength(0);
    hold.release();
    resetWalletCoordinatorForTests();
  });

  it("keeps Sending… while a spend is still in flight", async () => {
    const { leaseSpendPriority, resetWalletCoordinatorForTests } = await import(
      "./walletCoordinator"
    );
    resetWalletCoordinatorForTests();
    const hold = leaseSpendPriority("send-collectable");
    noteOutboundSendPending({
      pendingId: "still-running",
      sats: 1,
      to: "1abc",
      item: { name: "Fox", origin: `${TX}_0`, outpoint: `${TX}.0` },
    });
    expect(expireStaleOutboundPending(90_000, Date.now() + 91_000)).toBe(0);
    expect(isPendingActivity(listRecentActivity(10)[0]!)).toBe(true);
    hold.release();
    expect(expireStaleOutboundPending(90_000, Date.now() + 91_000)).toBe(1);
    expect(isFailedActivity(listRecentActivity(10)[0]!)).toBe(true);
    resetWalletCoordinatorForTests();
  });

  it("does not fail a Sending… row that already has a signed txid", () => {
    noteOutboundSendPending({
      pendingId: "signed-pending",
      sats: 1,
      to: "1abc",
    });
    const pending = listRecentActivity(10)[0]!;
    upsertAppActivity({
      origin: pending.origin,
      kind: "spent",
      sats: 1,
      method: "send",
      pendingId: "signed-pending",
      txid: TX,
      status: "pending",
    });
    expect(
      failOutboundSendPending({
        pendingId: "signed-pending",
        reason: "timeout",
      })
    ).toBe(false);
    expect(isFailedActivity(listRecentActivity(10)[0]!)).toBe(false);
    expect(expireStaleOutboundPending(90_000, Date.now() + 91_000)).toBe(0);
  });

  it("settles onto the transaction's existing row when its pending row is gone", () => {
    // The app bridge already recorded this transaction under the app origin;
    // the wallet's own pending row was swept before the send completed.
    upsertAppActivity({
      origin: "wallet-reference-demo",
      kind: "spent",
      sats: 700,
      method: "createAction",
      note: "Paid wallet-reference-demo",
      txid: TX,
    });
    noteOutboundSendComplete({
      pendingId: "swept-away",
      txid: TX,
      sats: 700,
      to: "1abc",
    });
    const rows = listRecentActivity(10).filter((row) => row.txid === TX);
    expect(rows).toHaveLength(1);
    expect(rows[0]?.pendingId).toBe("swept-away");
  });

  it("still opens a fresh Sending… row when there is no txid to match", () => {
    noteOutboundSendPending({ pendingId: "first", sats: 100, to: "1abc" });
    noteOutboundSendPending({ pendingId: "second", sats: 100, to: "1abc" });
    expect(listRecentActivity(10)).toHaveLength(2);
  });

  it("revives a failed signed send once the cheque is known live", () => {
    noteOutboundSendPending({ pendingId: "late", sats: 500, to: "1abc" });
    failOutboundSendPending({ pendingId: "late", reason: "timeout" });
    noteOutboundSendComplete({
      pendingId: "late",
      txid: TX,
      sats: 500,
      to: "1abc",
    });
    const row = listRecentActivity(10)[0]!;
    expect(row.txid).toBe(TX);
    expect(
      noteOutboundSendBroadcastFailed({ txid: TX, reason: "Already spent" })
    ).toBe(true);
    expect(isFailedActivity(listRecentActivity(10)[0]!)).toBe(true);
    expect(reviveFailedOutboundByTxid(TX)).toBe(true);
    expect(isFailedActivity(listRecentActivity(10)[0]!)).toBe(false);
  });

  it("labels failed market listings separately from sends", () => {
    recordWalletEvent({
      method: "market-list",
      note: "Failed: Listed KING for 5,000 sats",
      status: "failed",
      failureReason: "amt-mismatch",
      item: { name: "KING", origin: "aa".repeat(32) },
    });
    const row = listRecentActivity(10)[0]!;
    expect(activityEntryTitle(row)).toBe("KING listing failed");
    expect(isFailedMarketListingActivity(row)).toBe(true);
  });

  it("surfaces amt-mismatch / ITEM_ORIGIN_UNPROVEN when failureReason is an object", () => {
    noteOutboundSendPending({
      pendingId: "obj-fail",
      sats: 500,
      to: "1abc",
    });
    expect(
      failOutboundSendPending({
        pendingId: "obj-fail",
        reason: {
          code: "ITEM_ORIGIN_UNPROVEN",
          description: "amt-mismatch",
        },
      })
    ).toBe(true);
    const row = listRecentActivity(10)[0]!;
    expect(activityFailureReason(row)).toBe("amt-mismatch");
    expect(activityFailureLabel(row)).toBe("amt-mismatch");
  });

  it("keeps a failed send in Activity with the why", () => {
    noteOutboundSendPending({
      pendingId: "poison",
      sats: 500,
      to: "1abc",
    });
    expect(
      failOutboundSendPending({
        pendingId: "poison",
        reason: "undefined is not iterable",
      })
    ).toBe(true);
    const row = listRecentActivity(10)[0]!;
    expect(isFailedActivity(row)).toBe(true);
    expect(activityFailureReason(row)).toBe("undefined is not iterable");
    expect(activityFailureLabel(row)).toBe("Missing script");
    expect(row.sats).toBe(500);
    // A second fail on an already-failed row is a no-op.
    expect(
      failOutboundSendPending({
        pendingId: "poison",
        reason: "should not replace",
      })
    ).toBe(false);
    expect(activityFailureReason(listRecentActivity(10)[0]!)).toBe(
      "undefined is not iterable"
    );
  });

  it("keeps settled Activity rows when the tx is absent from explorers", async () => {
    noteOutboundSendComplete({
      pendingId: "ghost",
      txid: "bb".repeat(32),
      sats: 500,
      to: "1abc",
    });
    expect(listRecentActivity(10)).toHaveLength(1);
    const pruned = await pruneMissingOnChainActivity(
      "main",
      async () => false,
      { minAgeMs: 0 }
    );
    expect(pruned).toBe(0);
    expect(listRecentActivity(10)).toHaveLength(1);
  });

  it("keeps a settled item send whose txid 404s (payee has not broadcast)", async () => {
    // peerDeliver: the payee broadcasts, so a 404 is expected for a while. The
    // tip already left the basket — pruning the row leaves the details panel
    // showing "Transaction not found" for a transfer that really happened.
    noteOutboundSendComplete({
      pendingId: "item-send",
      txid: "ee".repeat(32),
      sats: 1,
      to: "1abc",
      item: { name: "Pixel Fox", origin: "aa_0", outpoint: "aa.0" },
    });
    expect(listRecentActivity(10)).toHaveLength(1);

    const pruned = await pruneMissingOnChainActivity(
      "main",
      async () => false,
      { minAgeMs: 0 }
    );

    expect(pruned).toBe(0);
    expect(listRecentActivity(10)[0]?.item?.name).toBe("Pixel Fox");
  });

  it("keeps aged pending receives when explorers have no transaction", async () => {
    noteInboundReceivePending({ txid: "cc".repeat(32), sats: 100 });
    noteInboundReceivePending({
      txid: "dd".repeat(32),
      item: true,
      itemName: "Fox",
    });
    const aged = listRecentActivity(10).map((e) => ({
      ...e,
      at: Date.now() - 120_000,
    }));
    store.set("handcash.brc100.appActivity", JSON.stringify(aged));

    const pruned = await pruneMissingOnChainActivity(
      "main",
      async () => false,
      {
        minAgeMs: 0,
        pendingMinAgeMs: 60_000,
      }
    );
    expect(pruned).toBe(0);
    const left = listRecentActivity(10);
    expect(left).toHaveLength(2);
    expect(isGhostTxSuppressed("cc".repeat(32))).toBe(false);
  });

  it("refuses to re-pin Verifying… for a suppressed ghost txid", () => {
    rememberGhostTx(TX);
    noteInboundReceivePending({
      txid: TX,
      sats: 99,
      item: true,
      itemName: "Fox",
    });
    expect(listRecentActivity(10)).toHaveLength(0);
  });

  it("removeActivityForTxids drops Sent rows for ghost attempts", () => {
    noteOutboundSendComplete({
      pendingId: "a",
      txid: TX,
      sats: 1,
      to: "1abc",
      item: { name: "Fox", origin: `${TX}_0`, outpoint: `${TX}.0` },
    });
    expect(removeActivityForTxids([TX])).toBe(1);
    expect(listRecentActivity(10)).toHaveLength(0);
  });

  it("does not remove or fail rows pinned by Arcade submit", () => {
    rememberArcadeSubmitContact(TX);
    noteOutboundSendComplete({
      pendingId: "arc",
      txid: TX,
      sats: 500,
      to: "1Pay",
    });
    expect(
      noteOutboundSendBroadcastFailed({ txid: TX, reason: "Not sent" })
    ).toBe(false);
    expect(removeActivityForTxids([TX])).toBe(0);
    expect(listRecentActivity(10)).toHaveLength(1);
  });

  it("labels irreversible burns as burns rather than sends", () => {
    const burn: ActivityEntry = {
      id: "burn-1",
      origin: "handcash",
      kind: "spent",
      sats: 1,
      at: Date.now(),
      method: "burn-token",
      status: "complete",
      item: {
        name: "CHIPS",
        origin: `${TX}_0`,
        tokenId: `${TX}_0`,
        amt: "25",
        dec: 0,
      },
    };
    expect(activityEntryTitle(burn)).toBe("Burned 25 CHIPS");
    expect(activityEntryTitle({ ...burn, status: "pending" })).toBe(
      "Burning CHIPS…"
    );
    expect(activityEntryTitle({ ...burn, status: "failed" })).toBe(
      "CHIPS not burned"
    );
  });
});

describe("burn activity handoff", () => {
  beforeEach(() => {
    store.clear();
    clearAppActivity();
  });

  it("keeps one visible row from queued through terminal failure", () => {
    const pendingId = "burn-test";
    const item = {
      name: "Fox",
      origin: `${"a".repeat(64)}_0`,
      outpoint: `${"b".repeat(64)}.0`,
    };
    upsertAppActivity({
      origin: WALLET_ACTIVITY_ORIGIN,
      kind: "spent",
      sats: 1,
      method: "burn-collectable",
      item,
      burn: { asset: "1sat", destroyedAmount: "1" },
      status: "pending",
      pendingId,
    });
    expect(listRecentActivity(10)[0]).toMatchObject({
      method: "burn-collectable",
      status: "pending",
      pendingId,
    });

    upsertAppActivity({
      origin: WALLET_ACTIVITY_ORIGIN,
      kind: "spent",
      sats: 1,
      method: "burn-collectable",
      item,
      burn: { asset: "1sat", destroyedAmount: "1" },
      status: "failed",
      pendingId,
      failureReason: "source transaction timed out",
    });
    const rows = listRecentActivity(10);
    expect(rows).toHaveLength(1);
    expect(rows[0]).toMatchObject({
      status: "failed",
      failureReason: "source transaction timed out",
    });
  });
});

describe("batchActivityWrites", () => {
  beforeEach(() => {
    store.clear();
    clearAppActivity();
  });

  it("writes a bulk send's rows once and reads them back mid-batch", () => {
    let writes = 0;
    const set = store.set.bind(store);
    store.set = (key: string, value: string) => {
      if (key === "handcash.brc100.appActivity") writes += 1;
      return set(key, value);
    };
    try {
      const seenMidBatch = batchActivityWrites(() => {
        for (let i = 0; i < 40; i++) {
          noteOutboundSendPending({
            pendingId: `bulk-${i}`,
            sats: 1,
            to: "1abc",
            item: { name: `Fox ${i}`, origin: `${"cd".repeat(32)}_${i}`, outpoint: `${"cd".repeat(32)}.${i}` },
            sendGroupId: "bulk",
          });
        }
        return listRecentActivity(100).filter((row) => row.sendGroupId === "bulk").length;
      });
      expect(seenMidBatch).toBe(40);
      expect(writes).toBe(1);
      expect(listRecentActivity(100).filter((row) => row.sendGroupId === "bulk")).toHaveLength(40);
    } finally {
      store.set = set;
    }
  });
});

describe("pending row deadlines", () => {
  const TX = "e".repeat(64);
  let release: (() => void) | null = null;

  beforeEach(async () => {
    vi.useFakeTimers();
    store.clear();
    clearAppActivity();
    const { resetWalletCoordinatorForTests } = await import("./walletCoordinator");
    resetWalletCoordinatorForTests();
  });

  afterEach(() => {
    release?.();
    release = null;
    vi.useRealTimers();
  });

  it("names the earliest deadline among Verifying… and unsigned Sending… rows", () => {
    expect(
      nextPendingExpiryAt([
        entry({ id: "in", kind: "earned", status: "pending", at: 1_000 }),
        entry({ id: "out", kind: "spent", status: "pending", at: 20_000 }),
        entry({ id: "signed", kind: "spent", status: "pending", at: 0, txid: TX }),
        entry({ id: "done", kind: "earned", at: 0 }),
      ])
    ).toBe(110_000);
    expect(
      nextPendingExpiryAt([entry({ kind: "spent", status: "pending", at: 0, txid: TX })])
    ).toBeNull();
  });

  it("drops a Verifying… receive at its own deadline, without a timer before or after", () => {
    release = watchActivityExpiry();
    expect(vi.getTimerCount()).toBe(0);
    noteInboundReceivePending({ txid: TX, item: true, itemName: "Fox", outpoint: `${TX}.0` });
    expect(vi.getTimerCount()).toBe(1);
    vi.advanceTimersByTime(119_999);
    expect(isPendingActivity(listRecentActivity(10)[0]!)).toBe(true);
    vi.advanceTimersByTime(1);
    expect(listRecentActivity(10)).toHaveLength(0);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("fails a priced Sending… row at its deadline once the spend lets go", async () => {
    const { leaseSpendPriority } = await import("./walletCoordinator");
    release = watchActivityExpiry();
    const hold = leaseSpendPriority("send-collectable");
    noteOutboundSendPending({
      pendingId: "deadline",
      sats: 1,
      to: "1abc",
      item: { name: "Fox", origin: `${TX}_0`, outpoint: `${TX}.0` },
    });
    vi.advanceTimersByTime(60_000);
    hold.touch();
    vi.advanceTimersByTime(30_000);
    expect(isPendingActivity(listRecentActivity(10)[0]!)).toBe(true);
    hold.release();
    vi.advanceTimersByTime(5_000);
    expect(isFailedActivity(listRecentActivity(10)[0]!)).toBe(true);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("stops scheduling once nobody watches", () => {
    const stop = watchActivityExpiry();
    noteInboundReceivePending({ txid: TX, item: true, itemName: "Fox", outpoint: `${TX}.0` });
    stop();
    expect(vi.getTimerCount()).toBe(0);
    vi.advanceTimersByTime(120_000);
    expect(isPendingActivity(listRecentActivity(10)[0]!)).toBe(true);
  });

  it("keeps one row per BNT action instead of overwriting the top row", () => {
    const tx = (n: number) => String(n).repeat(64).slice(0, 64);
    const A = "a".repeat(64) + "_0";
    const B = "b".repeat(64) + "_0";
    const tok = (id: string, amt: string) => ({ name: "T", origin: id, tokenId: id, amt, dec: 0 });
    const rec = (kind: "earned" | "spent", method: string, txid: string, item: ReturnType<typeof tok>) =>
      recordAppActivity({ origin: "handcash", kind, sats: 0, method, note: method, txid, item });
    rec("earned", "mint-token", tx(1), tok(A, "100"));
    rec("earned", "mint-token", tx(2), tok(A, "50"));
    rec("spent", "send-token", tx(3), tok(A, "10"));
    rec("spent", "send-token", tx(4), tok(A, "10"));
    rec("earned", "mint-token", tx(5), tok(B, "7"));
    rec("spent", "burn-token", tx(6), tok(B, "7"));
    recordAppActivity({ origin: "handcash", kind: "earned", sats: 0, method: "mint-collectable", note: "i", txid: tx(7), item: { name: "Item", origin: B } });
    recordAppActivity({ origin: "handcash", kind: "earned", sats: 0, method: "mint-collectable", note: "i", txid: tx(8), item: { name: "Item", origin: B } });
    expect(listRecentActivity(20)).toHaveLength(8);
  });

  it("keeps the 10,000 DEMO issue row when 1,000 PAIR is issued next", async () => {
    const { composeActivityRecords } = await import("./activityRecords");
    const { mergeLiveActions } = await import("../features/activity/activityRowState");
    const demoId = "1f".repeat(20);
    const pairId = "2e".repeat(20);
    const issue = (id: string, sym: string, amt: string, txid: string) =>
      recordAppActivity({
        origin: "handcash",
        kind: "earned",
        sats: 0,
        method: "mint-token",
        note: `Issued ${sym}`,
        txid,
        item: { name: sym, origin: id, tokenId: id, amt, dec: 0 },
      });
    issue(demoId, "DEMO", "10000", "d".repeat(64));
    const live = [{ id: "act-pair", origin: "handcash", method: "issueBntAsset", face: "signing", startedAt: Date.now() }];
    issue(pairId, "PAIR", "1000", "e".repeat(64));
    const rows = listRecentActivity(20);
    expect(rows.map((r) => r.note).sort()).toEqual(["Issued DEMO", "Issued PAIR"]);
    const feed = mergeLiveActions(rows, live as never);
    const records = composeActivityRecords(feed);
    const told = records.map((r) => r.subject.note);
    expect(told).toContain("Issued DEMO");
    expect(told).toContain("Issued PAIR");
    expect(new Set(records.map((r) => r.key)).size).toBe(records.length);
  });

  it("keeps DEMO stored when a full store refuses the write that adds PAIR", () => {
    const issue = (sym: string, txid: string) =>
      recordAppActivity({
        origin: "handcash",
        kind: "earned",
        sats: 0,
        method: "mint-token",
        note: `Issued ${sym}`,
        txid,
        item: { name: sym, origin: txid.slice(0, 40), tokenId: txid.slice(0, 40), amt: "1", dec: 0 },
      });
    const error = vi.spyOn(console, "error").mockImplementation(() => {});
    try {
      issue("DEMO", "d".repeat(64));
      const [key] = [...store.keys()];
      const storedDemo = store.get(key)!;
      // Full: the two-row body no longer fits, a one-row body still would.
      quota.max = storedDemo.length + 10;
      issue("PAIR", "e".repeat(64));
      expect(store.get(key)).toBe(storedDemo);
      expect(listRecentActivity(20).map((r) => r.note).sort()).toEqual(["Issued DEMO", "Issued PAIR"]);
      quota.max = Infinity;
      issue("NEXT", "f".repeat(64));
      expect(JSON.parse(store.get(key)!).data.map((r: { note: string }) => r.note)).toEqual([
        "Issued DEMO",
        "Issued PAIR",
        "Issued NEXT",
      ]);
    } finally {
      quota.max = Infinity;
      error.mockRestore();
    }
  });
});
