// Copyright HandCash. Licensed under the Apache License, Version 2.0.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

import {
  DevWallet,
  DevWalletError,
  ErrorCode,
  SqliteWalletStore,
  arcadeBroadcaster,
  bitailsBroadcaster,
  wocBroadcaster,
  CompositeBroadcaster,
  classifyArcadeResponse,
  generateSampleBeefFixtures,
  signPaymentReceipt,
  verifyPaymentReceipt,
} from '../src/index.mjs';
import { createMockWalletEnv, createSyntheticFundingBeef } from '../src/testing.mjs';

test('Req 6 & 8: all 13 pass/fail sample BEEF fixtures match expected verdicts and error codes', async () => {
  const fixtures = generateSampleBeefFixtures();
  assert.ok(fixtures.length >= 13);
  const wallet = new DevWallet({
    privateKey: '11'.repeat(32),
    broadcasters: [],
  });

  for (const fx of fixtures) {
    if (fx.expectedValid) {
      const verified = await wallet.verifyBeefSpv(fx.beefBase64, {
        subjectTxid: fx.subjectTxid ?? undefined,
        network: fx.network,
        headers: fx.headers,
      });
      assert.equal(verified.subjectTxid, fx.subjectTxid, fx.id);
      assert.equal(verified.minedBlockHeight, fx.expectedMinedHeight, fx.id);
    } else {
      await assert.rejects(
        () => wallet.verifyBeefSpv(fx.beefBase64, {
          subjectTxid: fx.subjectTxid ?? undefined,
          network: fx.network,
          headers: fx.headers,
        }),
        (err) => {
          assert.ok(err instanceof DevWalletError, `${fx.id}: expected DevWalletError`);
          assert.equal(err.code, fx.expectedErrorCode, `${fx.id}: expected ${fx.expectedErrorCode}, got ${err.code} (${err.message})`);
          return true;
        },
      );
    }
  }
});

test('Req 2, 3, 4: BRC-29 payout -> PeerPay payment_inbox (BRC-104 + BRC-2) -> closed-site drain -> signed wallet acceptance receipt', async () => {
  const env = await createMockWalletEnv({ initialServerSatoshis: 100_000 });
  const playerIk = env.playerWallet.getIdentity().identityKey;
  const serverIk = env.serverWallet.getIdentity().identityKey;

  const payout = await env.serverWallet.createPayout({
    payoutId: 'win-round-1001',
    recipientIdentityKey: playerIk,
    satoshis: 25_000,
    note: 'Lil Bit jackpot #1001',
  });

  assert.equal(payout.payoutId, 'win-round-1001');
  assert.match(payout.txid, /^[0-9a-f]{64}$/);
  assert.equal(payout.satoshis, 25_000);
  assert.ok(payout.atomicBeef instanceof Uint8Array && payout.atomicBeef.length > 0);
  assert.equal(payout.remittance.protocol, 'brc29');
  assert.equal(payout.remittance.senderIdentityKey, serverIk);
  assert.equal(payout.remittance.recipientIdentityKey, playerIk);
  assert.ok(payout.remittance.derivationPrefix.length > 0);
  assert.ok(payout.remittance.derivationSuffix.length > 0);
  assert.ok(payout.remittance.brc29Uri.startsWith(`brc29:${playerIk}?txid=${payout.txid}`));
  assert.equal(payout.broadcast.status, 'accepted');
  assert.equal(payout.delivery.relayStatus, 'queued');
  assert.equal(payout.delivery.walletAcceptance, 'unknown');

  // Verify BRC-104 handshake occurred and PeerPay payload was encrypted in payment_inbox.
  assert.ok(env.messagebox.requests.some((r) => r.pathname === '/.well-known/auth'));
  const queued = env.messagebox.peekBox(playerIk, 'payment_inbox');
  assert.equal(queued.length, 1);
  assert.ok(JSON.parse(queued[0].body).encryptedMessage, 'payment_inbox body must be BRC-2 encrypted');

  // Player opens HandCash later (site closed), drains payment_inbox, verifies SPV, emits signed receipt.
  const ingested = await env.simulatePlayerWalletDrainAndAck();
  assert.equal(ingested.length, 1);
  assert.equal(ingested[0].utxo.satoshis, 25_000);
  assert.equal((await env.playerWallet.getBalance()).spendableSatoshis, 25_000);
  assert.equal(env.messagebox.peekBox(playerIk, 'payment_inbox').length, 0);

  // Server polls receipts and learns cryptographic wallet acceptance.
  const polled = await env.serverWallet.pollReceipts();
  assert.equal(polled.updatedPayouts.length, 1);
  const status = await env.serverWallet.getPayoutStatus('win-round-1001');
  assert.equal(status.delivery.walletAcceptance, 'accepted');
  assert.ok(status.delivery.walletAcceptedAtMs > 0);

  // Tampered receipt signature must fail verification.
  const validReceipt = signPaymentReceipt({
    recipientPrivateKey: '22'.repeat(32),
    senderIdentityKey: serverIk,
    txid: payout.txid,
    outputIndex: 0,
    status: 'accepted',
  });
  assert.equal(verifyPaymentReceipt({ senderPrivateKey: '11'.repeat(32), expectedRecipientIdentityKey: playerIk, receipt: validReceipt }), true);
  const tampered = { ...validReceipt, status: 'rejected' };
  assert.equal(verifyPaymentReceipt({ senderPrivateKey: '11'.repeat(32), expectedRecipientIdentityKey: playerIk, receipt: tampered }), false);
});

test('Req 3 & 6: incoming bet validation (verifyIncomingPayment + internalizePayment) and chaining BRC-29 change/bet UTXOs', async () => {
  const env = await createMockWalletEnv({ initialServerSatoshis: 0, initialPlayerSatoshis: 80_000 });
  const serverIk = env.serverWallet.getIdentity().identityKey;
  const playerIk = env.playerWallet.getIdentity().identityKey;

  // Player places a 30,000 sat BRC-29 bet to the server.
  const bet = await env.playerWallet.createPayout({
    payoutId: 'player-bet-1',
    recipientIdentityKey: serverIk,
    satoshis: 30_000,
    deliver: false,
  });

  // Wrong minimum amount must fail with OUTPUT_MISMATCH.
  await assert.rejects(
    () => env.serverWallet.verifyIncomingPayment({
      atomicBeef: bet.atomicBeef,
      senderIdentityKey: playerIk,
      derivationPrefix: bet.remittance.derivationPrefix,
      derivationSuffix: bet.remittance.derivationSuffix,
      minSatoshis: 50_000,
    }),
    (err) => err instanceof DevWalletError && err.code === ErrorCode.OUTPUT_MISMATCH,
  );

  // Server verifies & internalizes the bet UTXO.
  const credit = await env.serverWallet.internalizePayment({
    atomicBeef: bet.atomicBeef,
    senderIdentityKey: playerIk,
    derivationPrefix: bet.remittance.derivationPrefix,
    derivationSuffix: bet.remittance.derivationSuffix,
    minSatoshis: 30_000,
  });
  assert.equal(credit.utxo.satoshis, 30_000);
  assert.equal((await env.serverWallet.getBalance()).spendableSatoshis, 30_000);

  // Server immediately spends the internalized BRC-29 bet UTXO to pay back winnings.
  const win = await env.serverWallet.createPayout({
    payoutId: 'win-from-bet-1',
    recipientIdentityKey: playerIk,
    satoshis: 12_000,
  });
  assert.equal(win.broadcast.status, 'accepted');
  assert.equal(win.delivery.relayStatus, 'queued');

  // Server spends its own BRC-29 change output on a second payout.
  const win2 = await env.serverWallet.createPayout({
    payoutId: 'win-from-change-2',
    recipientIdentityKey: playerIk,
    satoshis: 5_000,
  });
  assert.equal(win2.broadcast.status, 'accepted');
  const drained = await env.simulatePlayerWalletDrainAndAck();
  assert.equal(drained.length, 2);
});

test('Req 5: idempotent retries by payoutId never double-spend, detect parameter conflict, and recover via retryPending', async () => {
  const env = await createMockWalletEnv({ initialServerSatoshis: 100_000 });
  const playerIk = env.playerWallet.getIdentity().identityKey;

  // First attempt: broadcaster times out (unknown) and messagebox returns 503 (retryable).
  env.queueBroadcastVerdicts({ status: 'unknown', reason: 'arcade timeout' });
  env.messagebox.injectNextFailure({ status: 503, error: 'relay busy' });

  const first = await env.serverWallet.createPayout({
    payoutId: 'idem-42',
    recipientIdentityKey: playerIk,
    satoshis: 15_000,
  });
  assert.equal(first.broadcast.status, 'unknown');
  assert.equal(first.delivery.relayStatus, 'retryable');
  assert.equal(env.broadcastCalls.length, 1);

  // Conflicting params for the same payoutId must throw IDEMPOTENCY_CONFLICT.
  await assert.rejects(
    () => env.serverWallet.createPayout({
      payoutId: 'idem-42',
      recipientIdentityKey: playerIk,
      satoshis: 20_000,
    }),
    (err) => err instanceof DevWalletError && err.code === ErrorCode.IDEMPOTENCY_CONFLICT,
  );

  // Retry with the exact same payoutId reuses the exact signed txid and finishes broadcast + delivery.
  const second = await env.serverWallet.createPayout({
    payoutId: 'idem-42',
    recipientIdentityKey: playerIk,
    satoshis: 15_000,
  });
  assert.equal(second.txid, first.txid);
  assert.equal(second.atomicBeefBase64, first.atomicBeefBase64);
  assert.equal(second.broadcast.status, 'accepted');
  assert.equal(second.delivery.relayStatus, 'queued');
  assert.equal(env.broadcastCalls.length, 2);

  // Third call is a pure no-op (no duplicate broadcast or duplicate inbox message).
  const third = await env.serverWallet.createPayout({
    payoutId: 'idem-42',
    recipientIdentityKey: playerIk,
    satoshis: 15_000,
  });
  assert.equal(third.txid, first.txid);
  assert.equal(env.broadcastCalls.length, 2);
  assert.equal(env.messagebox.peekBox(playerIk, 'payment_inbox').length, 1);

  // Also verify retryPending drives stuck payouts to completion.
  env.queueBroadcastVerdicts({ status: 'unknown', reason: 'network blip' });
  env.messagebox.injectNextFailure({ status: 503, error: 'offline' });
  const stuck = await env.serverWallet.createPayout({
    payoutId: 'idem-43',
    recipientIdentityKey: playerIk,
    satoshis: 5_000,
  });
  assert.equal(stuck.broadcast.status, 'unknown');
  assert.equal(stuck.delivery.relayStatus, 'retryable');

  const retried = await env.serverWallet.retryPending();
  assert.equal(retried.retriedBroadcast, 1);
  assert.equal(retried.retriedDelivery, 1);
  const recovered = await env.serverWallet.getPayoutStatus('idem-43');
  assert.equal(recovered.broadcast.status, 'accepted');
  assert.equal(recovered.delivery.relayStatus, 'queued');
});

test('Req 2: SqliteWalletStore persists UTXOs, balances, and payout statuses across restarts', async () => {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'hc-dev-wallet-'));
  const dbPath = path.join(tmpDir, 'wallet.sqlite');
  try {
    const store1 = new SqliteWalletStore(dbPath);
    const env1 = await createMockWalletEnv({ serverStore: store1, initialServerSatoshis: 90_000 });
    const playerIk = env1.playerWallet.getIdentity().identityKey;

    const payout = await env1.serverWallet.createPayout({
      payoutId: 'sqlite-payout-1',
      recipientIdentityKey: playerIk,
      satoshis: 20_000,
    });
    const bal1 = await env1.serverWallet.getBalance();
    assert.ok(bal1.spendableSatoshis > 69_000 && bal1.spendableSatoshis < 70_000);
    await env1.serverWallet.close();

    // Reopen fresh DevWallet pointing at the same SQLite file.
    const store2 = new SqliteWalletStore(dbPath);
    const wallet2 = new DevWallet({
      privateKey: '11'.repeat(32),
      store: store2,
      broadcasters: [],
    });
    const bal2 = await wallet2.getBalance();
    assert.deepEqual(bal2, bal1);
    const saved = await wallet2.getPayoutStatus('sqlite-payout-1');
    assert.equal(saved.txid, payout.txid);
    assert.equal(saved.broadcast.status, 'accepted');
    assert.equal(saved.delivery.relayStatus, 'queued');
    await wallet2.close();
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
});

test('Req 7: configurable broadcasters classify accepted / rejected / unknown and fall back cleanly', async () => {
  assert.equal(classifyArcadeResponse(200, JSON.stringify({ txStatus: 'SEEN_ON_NETWORK' })).status, 'accepted');
  assert.equal(classifyArcadeResponse(503, 'service unavailable').status, 'unknown');
  assert.equal(classifyArcadeResponse(429, 'rate limit').status, 'unknown');
  const ds = classifyArcadeResponse(460, JSON.stringify({
    txStatus: 'DOUBLE_SPEND_ATTEMPTED',
    detail: 'double_spend detected',
    competingTxs: ['aa'.repeat(32)],
  }));
  assert.equal(ds.status, 'rejected');
  assert.equal(ds.permanent, true);
  assert.equal(ds.conflictTxid, 'aa'.repeat(32));

  // Arcade 503 -> Bitails fallback accepts -> overall verdict is accepted.
  const funding = createSyntheticFundingBeef('11'.repeat(32), 50_000);
  const calls = [];
  const composite = new CompositeBroadcaster([
    arcadeBroadcaster({
      fetch: async (url) => {
        calls.push(url);
        return new Response('busy', { status: 503 });
      },
    }),
    bitailsBroadcaster({
      fetch: async (url) => {
        calls.push(url);
        return new Response(JSON.stringify({ txid: funding.txid }), { status: 200 });
      },
    }),
    wocBroadcaster({
      fetch: async (url) => {
        calls.push(url);
        return new Response('ok', { status: 200 });
      },
    }),
  ]);
  const verdict = await composite.broadcast({
    txid: funding.txid,
    atomicBeef: funding.atomicBeef,
  });
  assert.equal(verdict.status, 'accepted');
  assert.equal(verdict.provider, 'bitails');
  assert.equal(calls.length, 2, 'UntilSuccess stops after Bitails accepts');
});

test('Req 2 & 8: testnet mode and custom KeyProvider work with zero HandCash dependencies', async () => {
  const wallet = new DevWallet({
    privateKey: { getPrivateKey: () => '33'.repeat(32) },
    network: 'testnet',
    broadcasters: [],
  });
  const id = wallet.getIdentity();
  assert.equal(id.network, 'testnet');
  assert.match(id.identityKey, /^(02|03)[0-9a-f]{64}$/);
  assert.match(id.p2pkhAddress, /^[mn][1-9A-HJ-NP-Za-km-z]{25,34}$/);
});
