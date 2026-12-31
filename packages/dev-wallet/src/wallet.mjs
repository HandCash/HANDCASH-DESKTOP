// Copyright HandCash. Licensed under the Apache License, Version 2.0.
// Self-custodial BSV Developer Server Wallet (`@handcash/dev-wallet`, Node 22+ entry).

import { loadCryptoBackend } from './crypto/backend.mjs';
import { DevWalletBase } from './wallet-core.mjs';

export class DevWallet extends DevWalletBase {
  constructor(options = {}) {
    super(options, loadCryptoBackend);
  }
}
