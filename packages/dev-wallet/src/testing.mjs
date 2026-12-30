// Copyright HandCash. Licensed under the Apache License, Version 2.0.
// Offline zero-real-money test harness for developer integrations (CI / local dev):
// includes synthetic funded AtomicBEEF anchored to genesis PoW, programmable broadcaster,
// mock BRC-104 PeerPay messagebox relay, and simulated player wallet emitting signed receipts.

import crypto from 'node:crypto';
import { DevWallet } from './wallet.mjs';
import { MemoryWalletStore } from './stores/memory.mjs';
import { customBroadcaster } from './broadcasters.mjs';
import { signPaymentReceipt } from './messagebox.mjs';
import { generateSampleBeefFixtures, mainnetGenesisCoinbaseTx, makeSingleTxBump } from './fixtures.mjs';
import {
  BRC104_AUTH_VERSION,
  KeyDeriver,
  bytesToHex,
  p2pkhLockingScriptFromPubkey,
  publicKeyFromPrivate,
} from './crypto/secp256k1.mjs';
import { Beef, MAINNET_GENESIS, Transaction } from './crypto/beef.mjs';

export function createMockMessageboxServer({ serverPrivateKey = '66'.repeat(32), baseUrl = 'https://mock-box.local/v1/messagebox' } = {}) {
  const serverDeriver = new KeyDeriver(serverPrivateKey);
  const sessions = new Map();
  const boxes = new Map(); // key `${recipient}:${box}` -> Map<messageId, msg>
  let nextFailure = null;
  const requests = [];

  function boxMap(recipient, box) {
    const k = `${recipient.toLowerCase()}:${box}`;
    if (!boxes.has(k)) boxes.set(k, new Map());
    return boxes.get(k);
  }

  const fetch = async (url, init = {}) => {
    const parsed = new URL(url);
    const bodyText = init.body ? Buffer.from(init.body).toString('utf8') : '';
    const headers = Object.fromEntries(Object.entries(init.headers || {}).map(([k, v]) => [k.toLowerCase(), String(v)]));
    requests.push({ url, pathname: parsed.pathname, headers, bodyText });

    if (parsed.pathname === '/.well-known/auth') {
      const req = JSON.parse(bodyText);
      const serverNonce = crypto.randomBytes(32).toString('base64');
      const preimage = Buffer.concat([
        Buffer.from(req.initialNonce, 'base64'),
        Buffer.from(serverNonce, 'base64'),
      ]);
      const sig = serverDeriver.createSignature([2, 'auth message signature'], `${req.initialNonce} ${serverNonce}`, req.identityKey, preimage);
      sessions.set(serverNonce, req.identityKey.toLowerCase());
      return new Response(JSON.stringify({
        version: BRC104_AUTH_VERSION,
        messageType: 'initialResponse',
        identityKey: serverDeriver.identityKeyHex,
        initialNonce: serverNonce,
        yourNonce: req.initialNonce,
        signature: bytesToHex(sig),
      }), { status: 200, headers: { 'Content-Type': 'application/json' } });
    }

    if (nextFailure) {
      const f = nextFailure;
      nextFailure = null;
      if (f instanceof Error) throw f;
      return new Response(JSON.stringify({ status: 'error', error: f.error || 'injected' }), { status: f.status || 503 });
    }

    const sender = (headers['x-bsv-auth-identity-key'] || headers['x-brc33-identity'] || '').toLowerCase();
    if (!sender) {
      return new Response(JSON.stringify({ status: 'error', error: 'auth-required' }), { status: 401 });
    }

    const body = bodyText ? JSON.parse(bodyText) : {};
    if (parsed.pathname.endsWith('/sendMessage')) {
      const m = body.message || {};
      const recipient = String(m.recipient || '').toLowerCase();
      const box = m.messageBox || 'inbox';
      const messageId = m.messageId || crypto.randomBytes(16).toString('hex');
      const store = boxMap(recipient, box);
      const duplicate = store.has(messageId);
      if (!duplicate) {
        store.set(messageId, { messageId, sender, body: m.body, createdAt: Date.now() });
      }
      return new Response(JSON.stringify({ status: 'success', messageId, duplicate }), { status: 200 });
    }

    if (parsed.pathname.endsWith('/listMessages')) {
      const box = body.messageBox || 'inbox';
      const store = boxMap(sender, box);
      return new Response(JSON.stringify({ status: 'success', messages: [...store.values()] }), { status: 200 });
    }

    if (parsed.pathname.endsWith('/acknowledgeMessage')) {
      const box = body.messageBox || 'inbox';
      const store = boxMap(sender, box);
      for (const id of body.messageIds || []) store.delete(id);
      return new Response(JSON.stringify({ status: 'success' }), { status: 200 });
    }

    return new Response(JSON.stringify({ status: 'error', error: 'not-found' }), { status: 404 });
  };

  return {
    baseUrl,
    fetch,
    requests,
    injectNextFailure(failure) { nextFailure = failure; },
    peekBox(recipientIdentityKey, boxName = 'payment_inbox') {
      return [...boxMap(recipientIdentityKey, boxName).values()];
    },
  };
}

export function createSyntheticFundingBeef(recipientPrivateKeyHex, satoshis = 100_000) {
  const coinbase = mainnetGenesisCoinbaseTx();
  const coinbaseTxid = coinbase.txidHex();
  const pub = publicKeyFromPrivate(Buffer.from(recipientPrivateKeyHex, 'hex'));
  const lock = p2pkhLockingScriptFromPubkey(pub);
  const fundingTx = new Transaction({
    version: 1,
    inputs: [{ prevTxid: coinbaseTxid, prevVout: 0, unlockingScript: Buffer.from([0x51]), sequence: 0xffffffff }],
    outputs: [{ satoshis, lockingScript: lock }],
    lockTime: 0,
  });
  const txid = fundingTx.txidHex();
  const beef = new Beef();
  beef.mergeRawTx(coinbase.toBytes());
  beef.bumps.push(makeSingleTxBump(coinbase, 0));
  beef.mergeRawTx(fundingTx.toBytes());
  beef.linkMatchingBumps();
  return {
    txid,
    vout: 0,
    satoshis,
    atomicBeef: beef.toAtomicBytes(txid),
    atomicBeefBase64: beef.toAtomicBytes(txid).toString('base64'),
    headers: [MAINNET_GENESIS],
  };
}

export async function createMockWalletEnv(options = {}) {
  const serverPrivateKey = options.serverPrivateKey || '11'.repeat(32);
  const playerPrivateKey = options.playerPrivateKey || '22'.repeat(32);
  const messagebox = createMockMessageboxServer();
  let broadcastVerdictQueue = [];
  const broadcastCalls = [];
  const knownTxStatuses = new Map();

  const broadcaster = customBroadcaster({
    name: 'mock-arcade',
    async broadcast(payload) {
      broadcastCalls.push(payload);
      const next = broadcastVerdictQueue.length
        ? broadcastVerdictQueue.shift()
        : { status: 'accepted', statusCode: 200 };
      if (next.status === 'accepted') {
        knownTxStatuses.set(payload.txid, { status: 'accepted', txStatus: 'SEEN_ON_NETWORK' });
      } else if (next.status === 'rejected') {
        knownTxStatuses.set(payload.txid, { status: 'rejected', permanent: Boolean(next.permanent), reason: next.reason });
      }
      return next;
    },
    async queryStatus(txid) {
      return knownTxStatuses.get(txid) || { status: 'unknown' };
    },
  });

  const serverWallet = new DevWallet({
    privateKey: serverPrivateKey,
    network: 'mainnet',
    store: options.serverStore || new MemoryWalletStore(),
    broadcasters: [broadcaster],
    messageboxUrl: messagebox.baseUrl,
    fetch: messagebox.fetch,
    headers: [MAINNET_GENESIS],
    cryptoBackend: options.cryptoBackend || 'auto',
  });

  const playerWallet = new DevWallet({
    privateKey: playerPrivateKey,
    network: 'mainnet',
    store: options.playerStore || new MemoryWalletStore(),
    broadcasters: [broadcaster],
    messageboxUrl: messagebox.baseUrl,
    fetch: messagebox.fetch,
    headers: [MAINNET_GENESIS],
    cryptoBackend: options.cryptoBackend || 'auto',
  });

  if (options.initialServerSatoshis !== 0) {
    const funding = createSyntheticFundingBeef(serverPrivateKey, options.initialServerSatoshis ?? 100_000);
    await serverWallet.importFundingUtxo({ atomicBeef: funding.atomicBeef, vout: 0 });
  }
  if (options.initialPlayerSatoshis) {
    const pFunding = createSyntheticFundingBeef(playerPrivateKey, options.initialPlayerSatoshis);
    await playerWallet.importFundingUtxo({ atomicBeef: pFunding.atomicBeef, vout: 0 });
  }

  // Simulate the player's HandCash wallet waking up later, draining `payment_inbox`,
  // verifying via verify_beef_spv, crediting its UTXO, and posting a signed receipt.
  async function simulatePlayerWalletDrainAndAck() {
    const listRes = await playerWallet.messagebox.postAuthenticated(
      playerPrivateKey,
      messagebox.baseUrl,
      'listMessages',
      'payment_inbox',
      { messageBox: 'payment_inbox' },
    );
    const messages = listRes.json?.messages || [];
    const ingested = [];
    const ackIds = [];
    for (const msg of messages) {
      let bodyStr = msg.body;
      const parsed = JSON.parse(bodyStr);
      if (parsed.encryptedMessage) {
        bodyStr = playerWallet.backend.decryptPeerPay({
          privateKey: playerPrivateKey,
          counterpartyIdentityKey: msg.sender,
          payload: parsed,
        }).plaintext;
      }
      const notice = JSON.parse(bodyStr);
      const dp = notice.customInstructions?.derivationPrefix || notice.derivationPrefix;
      const ds = notice.customInstructions?.derivationSuffix || notice.derivationSuffix;
      const result = await playerWallet.internalizePayment({
        atomicBeef: notice.transaction,
        senderIdentityKey: msg.sender,
        derivationPrefix: dp,
        derivationSuffix: ds,
        expectedOutputIndex: notice.outputIndex ?? 0,
        minSatoshis: notice.amount ?? 1,
      });
      ingested.push(result);
      ackIds.push(msg.messageId);

      const receipt = signPaymentReceipt({
        recipientPrivateKey: playerPrivateKey,
        senderIdentityKey: msg.sender,
        txid: result.utxo.txid,
        outputIndex: result.utxo.vout,
        status: 'accepted',
      });
      await playerWallet.messagebox.sendPaymentReceipt({
        recipientPrivateKey: playerPrivateKey,
        senderIdentityKey: msg.sender,
        receipt,
        messageboxUrl: messagebox.baseUrl,
      });
    }
    if (ackIds.length) {
      await playerWallet.messagebox.postAuthenticated(
        playerPrivateKey,
        messagebox.baseUrl,
        'acknowledgeMessage',
        'payment_inbox',
        { messageBox: 'payment_inbox', messageIds: ackIds },
      );
    }
    return ingested;
  }

  return {
    serverWallet,
    playerWallet,
    messagebox,
    broadcastCalls,
    queueBroadcastVerdicts(...verdicts) { broadcastVerdictQueue.push(...verdicts); },
    simulatePlayerWalletDrainAndAck,
    fixtures: generateSampleBeefFixtures(),
  };
}
