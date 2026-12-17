---
name: swaps-two-layer-routes
when: changing HandCash swaps routing, provider indexing, or Labs p2pAtomicSwaps
if: src/wallet/swap/routing.ts
---
Desktop Layer 1 custodial quotes, creates, and status go through BRC-CLOUD `/v1/swaps` (Exolix and ChangeNOW); provider keys stay on the cloud. P2P offers are still verified and ranked locally.
Taking still ranks P2P offers ahead of custodial routes when Labs `p2pAtomicSwaps` is off; that flag only hides maker UX (browse/publish). Direct swap fee is 33 bps.
