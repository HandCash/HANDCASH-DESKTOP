// Copyright HandCash. Licensed under the Apache License, Version 2.0.
// Runtime-agnostic WASM backend wrapper (zero Node.js imports).

import { DevWalletError, ErrorCode } from '../errors.mjs';

export function unwrapWasmEnvelope(rawJson) {
  const parsed = JSON.parse(rawJson);
  if (!parsed.ok) {
    throw new DevWalletError(
      parsed.error?.code || ErrorCode.SPV_VERIFICATION_FAILED,
      parsed.error?.message || 'WASM call failed',
    );
  }
  return parsed.data;
}

export function createWasmBackend(wasm) {
  return {
    kind: 'wasm',
    deriveIdentity(privateKey, network = 'mainnet') {
      return unwrapWasmEnvelope(wasm.derive_identity_key_json(JSON.stringify({ privateKey, network })));
    },
    deriveBrc29PaymentScript(req) {
      return unwrapWasmEnvelope(wasm.derive_brc29_payment_script_json(JSON.stringify(req)));
    },
    verifyBeefSpv(req) {
      return unwrapWasmEnvelope(wasm.verify_beef_spv_json(JSON.stringify(req)));
    },
    verifyIncomingPayment(req) {
      return unwrapWasmEnvelope(wasm.verify_incoming_payment_json(JSON.stringify(req)));
    },
    buildBrc29Payout(req) {
      return unwrapWasmEnvelope(wasm.build_brc29_payout_json(JSON.stringify(req)));
    },
    encryptPeerPay(req) {
      return unwrapWasmEnvelope(wasm.encrypt_peerpay_message_json(JSON.stringify(req)));
    },
    decryptPeerPay(req) {
      const payload = typeof req.payload === 'string' ? req.payload : JSON.stringify(req.payload);
      return unwrapWasmEnvelope(wasm.decrypt_peerpay_message_json(JSON.stringify({ ...req, payload })));
    },
    deterministicPeerPayMessageId(req) {
      return unwrapWasmEnvelope(wasm.deterministic_peerpay_message_id_json(JSON.stringify(req))).messageId;
    },
    verifyBrc103InitialResponse(req) {
      return unwrapWasmEnvelope(wasm.verify_brc103_initial_response_json(JSON.stringify(req)));
    },
    signBrc104Request(req) {
      return unwrapWasmEnvelope(wasm.sign_brc104_request_json(JSON.stringify(req))).headers;
    },
    buildBrc33AuthHeaders(req) {
      return unwrapWasmEnvelope(wasm.build_brc33_auth_headers_json(JSON.stringify(req))).headers;
    },
    defaultCheckpoints(network = 'mainnet') {
      return unwrapWasmEnvelope(wasm.default_checkpoints_json(network));
    },
    generateSampleBeefFixtures() {
      return unwrapWasmEnvelope(wasm.generate_sample_beef_fixtures_json());
    },
  };
}
