// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Platform-neutral cryptographic and encoding primitives for HandCash Wallet Engine.
//!
//! Backed strictly by audited, permissively licensed Rust crates (`k256`, `bip39`,
//! `bs58`, `ring`, `ripemd`, `sha2`, `hmac`, `hkdf`, `aes-gcm`, `argon2`, `zeroize`).

pub mod brc140;
pub mod brc29_uri;
pub mod brc39;
pub mod delta_seal;
pub mod encoding;
pub mod keys;
pub mod rejection;
pub mod standard_hd;
pub mod vault;
pub mod x25519_seal;

/// Canonical HandCash HTTPS proxy URL for BRC-CLOUD services (`https://handcash.io/services`).
/// Proxied by `items-market` (`/services/*` → `brc-cloud` upstream with `/services` stripped).
pub const HANDCASH_SERVICES_PROXY_URL: &str = "https://handcash.io/services";

/// Canonical BRC-CLOUD origin (`PUBLIC_BRC_CLOUD_ORIGIN` in `src/wallet/walletConfig.ts`).
/// Must stay on the live reachable BRC-CLOUD host until a custom domain has DNS + Worker routes.
pub const PUBLIC_BRC_CLOUD_ORIGIN: &str = "https://brc-cloud.bcryderman.workers.dev";

/// Canonical BRC-169 home handle namespace (`handcash.io`).
pub const HOME_HANDLE_DOMAIN: &str = "handcash.io";

/// Host component of [`PUBLIC_BRC_CLOUD_ORIGIN`] (retained separately from [`HOME_HANDLE_DOMAIN`]
/// so host allowlists never drop path checks on `https://handcash.io/services`).
pub const PUBLIC_BRC_CLOUD_HOST: &str = "brc-cloud.bcryderman.workers.dev";

/// Default BRC-CLOUD messagebox URL derived from [`PUBLIC_BRC_CLOUD_ORIGIN`].
pub const PUBLIC_BRC_CLOUD_MESSAGEBOX_URL: &str = "https://brc-cloud.bcryderman.workers.dev/v1/messagebox";

/// Canonical HandCash UTXO set worker URL (`HANDCASH_UTXO_SET_URL` in `walletConfig.ts`).
/// Queries HandCash's own indexed MongoDB UTXO set when proven by the export's keys.
pub const HANDCASH_UTXO_SET_URL: &str = "https://handcash-utxos.bcryderman.workers.dev";

#[cfg(test)]
mod origin_tests {
    use super::*;

    #[test]
    fn brc_cloud_constants_are_consistent() {
        assert_eq!(PUBLIC_BRC_CLOUD_ORIGIN, format!("https://{PUBLIC_BRC_CLOUD_HOST}"));
        assert_eq!(
            PUBLIC_BRC_CLOUD_MESSAGEBOX_URL,
            format!("{PUBLIC_BRC_CLOUD_ORIGIN}/v1/messagebox")
        );
        assert_eq!(HOME_HANDLE_DOMAIN, "handcash.io");
    }
}
