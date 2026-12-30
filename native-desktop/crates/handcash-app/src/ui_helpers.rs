// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Pure-Rust shared UI helpers, constants, and view models (zero Dioxus dependency).
//!
//! Used by both `native_ui` (pure `aeon-native` renderer) and backend modules such as
//! `solana.rs`, and re-exported from legacy `ui/*` modules during the transition.

pub const HANDCASH_MARKET_INVENTORY_URL: &str = "https://market.handcash.io/#/inventory";

pub const DEFAULT_AUTO_PAY_MAX_USD: f64 = 10.0;
pub const DEFAULT_AUTO_PAY_WINDOW_HOURS: u32 = 24;

/// Import source classification shared across `native_ui`, `legacy_import`, and `ui::import`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ImportSourceKind {
    HandCash,
    HandCashSsss,
    Twetch,
    Yours,
    Phrase,
    Wif,
}

impl ImportSourceKind {
    pub const ALL: &'static [Self] = &[
        Self::HandCash,
        Self::HandCashSsss,
        Self::Twetch,
        Self::Yours,
        Self::Phrase,
        Self::Wif,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::HandCash => "handcash",
            Self::HandCashSsss => "handcash-ssss",
            Self::Twetch => "twetch",
            Self::Yours => "yours",
            Self::Phrase => "phrase",
            Self::Wif => "wif",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::HandCash => "HandCash",
            Self::HandCashSsss => "Legacy HandCash (SSSS)",
            Self::Twetch => "Twetch",
            Self::Yours => "Yours Wallet",
            Self::Phrase => "Recovery phrase",
            Self::Wif => "Private key",
        }
    }

    pub const fn hint(self) -> &'static str {
        match self {
            Self::HandCash => "The two keys from HandCash → Settings → Export keys",
            Self::HandCashSsss => "Your 12-word legacy HandCash phrase plus the extra cloud share from support",
            Self::Twetch => "Your 12-word Twetch recovery phrase",
            Self::Yours => "The key file from Yours → Settings → Export keys",
            Self::Phrase => "12 or 24 words from any BSV wallet",
            Self::Wif => "One or more WIF private keys",
        }
    }

    pub const fn is_wallet_brand(self) -> bool {
        matches!(self, Self::HandCash | Self::HandCashSsss | Self::Twetch | Self::Yours)
    }
}

/// Fields submitted by `ImportSecretForm`.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct SecretFields {
    pub primary: String,
    pub secondary: String,
    pub passphrase: String,
    pub label: String,
}

impl std::fmt::Debug for SecretFields {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretFields")
            .field("primary", &"[REDACTED]")
            .field("secondary", &"[REDACTED]")
            .field("passphrase", &"[REDACTED]")
            .field("label", &self.label)
            .finish()
    }
}

pub fn secret_fields_ready(kind: ImportSourceKind, fields: &SecretFields) -> bool {
    if fields.primary.trim().is_empty() {
        return false;
    }
    if kind == ImportSourceKind::HandCash {
        let has_second = !fields.secondary.trim().is_empty();
        let has_two_xprvs = fields.primary.matches("xprv").count() >= 2;
        return has_second || has_two_xprvs;
    }
    if kind == ImportSourceKind::HandCashSsss {
        return !fields.secondary.trim().is_empty();
    }
    true
}

/// Network option for `NetworkPicker` and Solana/SPL listings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetworkAssetOption {
    pub value: String,
    pub name: String,
    pub sym: String,
    pub detail: Option<String>,
    pub disabled: bool,
}

/// Format base-unit token balances with decimal places and grouping (matching TS `formatTokenAmount`).
/// Bounds `dec` to `<= 18` to prevent OOM allocation from malicious metadata (`HC-S44-03`).
pub fn format_token_amount_str(raw: &str, dec: u8) -> String {
    let digits: String = raw
        .trim()
        .chars()
        .filter(|c| c.is_ascii_digit())
        .collect();
    let trimmed = digits.trim_start_matches('0');
    if trimmed.is_empty() {
        return "0".to_string();
    }
    let d = (dec as usize).min(18);
    if d == 0 {
        return group_decimal_digits(trimmed);
    }
    let (whole_raw, frac_raw) = if trimmed.len() <= d {
        ("0".to_string(), format!("{}{trimmed}", "0".repeat(d - trimmed.len())))
    } else {
        let split = trimmed.len() - d;
        (trimmed[..split].to_string(), trimmed[split..].to_string())
    };
    let frac = frac_raw.trim_end_matches('0');
    let whole = group_decimal_digits(&whole_raw);
    if frac.is_empty() {
        whole
    } else {
        format!("{whole}.{frac}")
    }
}

pub(crate) fn group_decimal_digits(digits: &str) -> String {
    let len = digits.len();
    let mut out = String::with_capacity(len + len / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (len - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

pub(crate) fn is_compressed_pubkey_hex_str(raw: &str) -> bool {
    let s = raw.trim();
    s.len() == 66
        && (s.starts_with("02") || s.starts_with("03"))
        && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Filters saved contacts for Send recipient autocomplete/picker lists.
///
/// Shows up to `limit` contacts when `raw_to` is empty and `show_when_empty` is
/// true, when the user types `$`/`@`, or when `raw_to` matches a contact's
/// handle, label, or identity key (case-insensitive). Excludes a contact whose
/// `$handle` or `identity_key` already exactly matches `raw_to`.
pub(crate) fn match_send_friends(
    friends: &[crate::state::FriendRecord],
    raw_to: &str,
    show_when_empty: bool,
    limit: usize,
) -> Vec<crate::state::FriendRecord> {
    let trimmed = raw_to.trim();
    if trimmed.is_empty() {
        return if show_when_empty {
            friends.iter().take(limit).cloned().collect()
        } else {
            Vec::new()
        };
    }
    let lower = trimmed.to_ascii_lowercase();
    let q = lower.trim_start_matches("@$").trim_start_matches('$').trim_start_matches('@');
    if q.is_empty() {
        return friends.iter().take(limit).cloned().collect();
    }
    friends
        .iter()
        .filter(|f| {
            let norm_handle = f
                .handle
                .as_deref()
                .map(|h| {
                    h.trim()
                        .trim_start_matches("@$")
                        .trim_start_matches('$')
                        .trim_start_matches('@')
                        .to_ascii_lowercase()
                })
                .filter(|h| !h.is_empty());
            let norm_ik = f.identity_key.trim().to_ascii_lowercase();
            let exact_handle = norm_handle
                .as_deref()
                .is_some_and(|h| format!("${h}") == lower);
            let exact_ik = !norm_ik.is_empty() && norm_ik == lower;
            if exact_handle || exact_ik {
                return false;
            }
            let handle_match = norm_handle.as_deref().is_some_and(|h| h.contains(q));
            let label_match = f.label.to_ascii_lowercase().contains(q);
            let ik_match = !norm_ik.is_empty() && norm_ik.contains(q);
            handle_match || label_match || ik_match
        })
        .take(limit)
        .cloned()
        .collect()
}

pub(crate) fn send_friend_target(friend: &crate::state::FriendRecord) -> String {
    friend
        .handle
        .as_deref()
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .map(|h| format!("${}", h.trim_start_matches('$').trim_start_matches('@')))
        .unwrap_or_else(|| friend.identity_key.clone())
}

pub(crate) fn send_friend_subtitle(friend: &crate::state::FriendRecord) -> String {
    friend
        .handle
        .as_deref()
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .map(|h| format!("${}", h.trim_start_matches('$').trim_start_matches('@')))
        .unwrap_or_else(|| crate::state::truncate_mid(&friend.identity_key, 12))
}

pub(crate) fn normalize_bnt_handle_needle(raw: &str) -> String {
    let low = raw.trim().to_ascii_lowercase();
    let home_suffix = format!("@{}", handcash_primitives::HOME_HANDLE_DOMAIN);
    let without_home = low.strip_suffix(&home_suffix).unwrap_or(&low);
    without_home
        .trim_start_matches(|c| c == '@' || c == '$')
        .trim()
        .to_string()
}

pub(crate) fn resolve_bnt_recipient_key(
    services: &crate::state::AppServices,
    summary: &crate::state::SessionSummary,
    raw: &str,
) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Enter a recipient $handle or identity key.".to_string());
    }
    let low = trimmed.to_ascii_lowercase();
    if is_compressed_pubkey_hex_str(&low) {
        return Ok(low);
    }
    let home_suffix = format!("@{}", handcash_primitives::HOME_HANDLE_DOMAIN);
    let is_explicit_handle =
        low.starts_with('$') || low.starts_with('@') || low.ends_with(&home_suffix);
    let needle = normalize_bnt_handle_needle(trimmed);
    if needle.is_empty() {
        return Err(format!(
            "Could not resolve recipient '{trimmed}'. Use a verified contact's $handle or a 66-hex identity key."
        ));
    }
    if is_compressed_pubkey_hex_str(&summary.identity_key) {
        let own_primary_match = !handcash_primitives::vault::is_placeholder_handle(&summary.handle)
            && normalize_bnt_handle_needle(&summary.handle) == needle;
        let own_claimed_match = own_primary_match
            || services
                .claimed_handles_for(&summary.chain, summary.account_index, &summary.identity_key)
                .into_iter()
                .any(|h| {
                    !handcash_primitives::vault::is_placeholder_handle(&h.handle)
                        && normalize_bnt_handle_needle(&h.handle) == needle
                });
        if own_claimed_match {
            return Ok(summary.identity_key.to_ascii_lowercase());
        }
    }
    // HC-S43-01 / HC-S31-05: Never allow an arbitrary mutable contact label to spoof a `$handle`,
    // and never accept a contact whose stored identity_key is not a valid 66-hex compressed pubkey.
    if is_explicit_handle {
        if let Some(friend) = services.list_friends().into_iter().find(|f| {
            is_compressed_pubkey_hex_str(&f.identity_key)
                && f.handle
                    .as_deref()
                    .map(normalize_bnt_handle_needle)
                    .filter(|h| !h.is_empty())
                    .is_some_and(|h| h == needle)
        }) {
            return Ok(friend.identity_key.trim().to_ascii_lowercase());
        }
        if !services.is_network_disabled() {
            if let Ok(verified) =
                crate::brc100_native::resolve_and_verify_cloud_handle(services, &needle)
            {
                return Ok(verified.identity_key);
            }
        }
        return Err(format!(
            "Could not verify handle '{trimmed}'. Ensure the handle has a valid BRC-169 certificate or use a 66-hex identity key."
        ));
    }
    if let Some(friend) = services.list_friends().into_iter().find(|f| {
        is_compressed_pubkey_hex_str(&f.identity_key)
            && (f.handle
                .as_deref()
                .map(normalize_bnt_handle_needle)
                .filter(|h| !h.is_empty())
                .is_some_and(|h| h == needle)
                || f.label.trim().to_ascii_lowercase() == needle)
    }) {
        return Ok(friend.identity_key.trim().to_ascii_lowercase());
    }
    Err(format!(
        "Could not resolve recipient '{trimmed}'. Use a verified contact's $handle or a 66-hex identity key."
    ))
}

/// Password re-authentication gate for revealing recovery material or rotating BRC-140 slices
/// (`src/components/WalletBackupPanel.tsx:ConfirmPasswordGate` parity).
pub(crate) fn verify_backup_reveal_gate(
    services: &crate::state::AppServices,
    password: &str,
) -> Result<(), String> {
    if services.current_session_summary().is_none() {
        return Err("Unlock your wallet first.".into());
    }
    if services.is_no_device_lock() {
        return Ok(());
    }
    if password.trim().is_empty() {
        return Err("Enter your HandCash password to continue.".into());
    }
    services.verify_password(password)
}

/// Scope metadata matching `CONNECT_GRANTED_SCOPES` in `src/wallet/appIdentity.ts`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionScopeInfo {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub allows: &'static [&'static str],
}

pub const CONNECT_GRANTED_SCOPES: &[PermissionScopeInfo] = &[
    PermissionScopeInfo {
        id: "identity",
        label: "Public identity key & profile",
        description: "Lets this app read your public identity key, display name, and avatar.",
        allows: &[
            "Read your public identity key",
            "Display your chosen handle or profile name",
        ],
    },
    PermissionScopeInfo {
        id: "receive",
        label: "Send you plain BSV",
        description: "Incoming plain BSV from this app is internalized automatically without a prompt.",
        allows: &["Deliver BSV payments directly into your wallet"],
    },
    PermissionScopeInfo {
        id: "sign-data",
        label: "Sign in & verify ownership",
        description: "Lets this app ask your wallet to prove identity and authenticate sessions.",
        allows: &[
            "Sign authentication challenges",
            "Verify signatures with your identity key",
        ],
    },
];

/// BRC-73 grant durations matching `GRANT_DURATIONS` in `src/wallet/permissions.ts`.
pub const GRANT_DURATIONS: &[(&str, &str)] = &[
    ("session", "Session"),
    ("day", "24h"),
    ("week", "7d"),
    ("month", "30d"),
    ("forever", "Until disconnected"),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpendingAuthorizationDeclaration {
    pub amount_sats: u64,
    pub label: String,
}

/// Pending prompt payload for permission dialogs and `native_ui::permissions`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingPromptView {
    pub id: u64,
    pub kind: String,
    pub origin: String,
    pub app_name: String,
    pub method: String,
    pub title: String,
    pub summary: String,
    pub details: Vec<String>,
    pub grant_duration: String,
    pub amount_primary: Option<String>,
    pub amount_secondary: Option<String>,
    pub amount_label: Option<String>,
    pub amount_note: Option<String>,
    pub item_outpoint: Option<String>,
    pub token_id: Option<String>,
    pub item_name: Option<String>,
    pub item_image_url: Option<String>,
    pub preview_kind: Option<String>,
    pub monthly_cap: Option<SpendingAuthorizationDeclaration>,
    pub signing_required: bool,
}

pub fn is_auto_payable_action(kind: Option<&str>, method: &str, title: Option<&str>) -> bool {
    if kind == Some("connect") {
        return false;
    }
    if method == "sendCoins" {
        return true;
    }
    if method != "createAction" && method != "signAction" {
        return false;
    }
    !matches!(
        title,
        Some(
            "Send item"
                | "Confirm item send"
                | "Release item"
                | "Send token"
                | "Confirm token send"
                | "Release token"
                | "Mint token"
                | "Mint item"
        )
    )
}

/// 1:1 port of `humanActionCopy` in `src/wallet/appIdentity.ts`.
pub fn human_action_copy(method: &str, title: Option<&str>) -> (&'static str, &'static str) {
    let title_str = title.unwrap_or("");
    if method == "walletPayment" {
        return ("Payment", "needs your approval to pay");
    }
    if matches!(title_str, "Send item" | "Confirm item send" | "Release item") {
        return ("Item transfer", "wants to send or release a collectable");
    }
    if matches!(title_str, "Send token" | "Confirm token send" | "Release token") {
        return ("Token transfer", "wants to send or release a fungible token");
    }
    if title_str == "Mint token" {
        return ("Identity mint", "wants to mint a token backed by your identity");
    }
    if title_str == "Receive token" {
        return ("Receive token", "wants to add a fungible token to your inventory");
    }
    if title_str == "Receive item" {
        return ("Receive item", "wants to add a collectable to your inventory");
    }
    if title_str == "View tokens" {
        return ("View tokens", "wants to see tokens in your wallet");
    }
    if title_str == "View Ordinals" || title_str == "View items" || method == "listOutputs" {
        return ("View Ordinals", "wants to see Ordinals in your wallet");
    }
    match method {
        "getBalance" => ("View BSV balance", "wants to see your BSV balance"),
        "listLtcDeposits" => ("View Litecoin balance", "wants to see your Litecoin balance"),
        "listArcUsd" => ("View USDC balance", "wants to see your USDC balance"),
        "listCoins" => {
            let lower = title_str.to_ascii_lowercase();
            if lower.contains("ltc") || lower.contains("litecoin") {
                ("View Litecoin balance", "wants to see your Litecoin balance")
            } else if lower.contains("bch") || lower.contains("bitcoin cash") {
                ("View Bitcoin Cash balance", "wants to see your Bitcoin Cash balance")
            } else if lower.contains("btc") || lower.contains("bitcoin") {
                ("View Bitcoin balance", "wants to see your Bitcoin balance")
            } else if lower.contains("doge") {
                ("View Dogecoin balance", "wants to see your Dogecoin balance")
            } else if lower.contains("sol") {
                ("View Solana balance", "wants to see your Solana balance")
            } else {
                ("View coin balance", "wants to see your coin balance")
            }
        }
        "createAction" => ("Payment request", "wants to make a payment"),
        "sendCoins" => {
            let lower = title_str.to_ascii_lowercase();
            if lower.contains("ltc") || lower.contains("litecoin") {
                ("Payment request", "wants to make a Litecoin payment")
            } else if lower.contains("bch") || lower.contains("bitcoin cash") {
                ("Payment request", "wants to make a Bitcoin Cash payment")
            } else if lower.contains("btc") || lower.contains("bitcoin") {
                ("Payment request", "wants to make a Bitcoin payment")
            } else if lower.contains("doge") {
                ("Payment request", "wants to make a Dogecoin payment")
            } else {
                ("Payment request", "wants to make a payment")
            }
        }
        "sendArcUsd" => ("Payment request", "wants to make a USDC payment"),
        "signAction" => ("Confirm payment", "wants you to confirm a payment"),
        "internalizeAction" => ("Incoming funds", "wants to add funds to your wallet"),
        "decrypt" => ("Decrypt", "wants to decrypt data with your keys"),
        "createSignature" => {
            if title_str == "Prove wallet identity" {
                ("Identity proof", "wants proof that this wallet approved its challenge")
            } else {
                ("Signature", "wants a signature from your wallet")
            }
        }
        "revealCounterpartyKeyLinkage" | 
        "revealSpecificKeyLinkage" => (
            "Key access",
            "wants to reveal key linkage details",
        ),
        "acquireCertificate" | "proveCertificate" | "relinquishCertificate" => (
            "Certificate",
            "wants to use a wallet certificate",
        ),
        "relinquishOutput" => ("Release funds", "wants to relinquish a wallet output"),
        "completeHandCashImport" => (
            "Save HandCash keys",
            "wants to save exported HandCash keys for review in Settings",
        ),
        _ => ("Wallet request", "wants to use your wallet"),
    }
}

/// Item entry shown in `ImportItemBrowser`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportBrowserItem {
    pub outpoint: String,
    pub name: String,
    pub shelf_label: String,
}

/// Resolved wallet identity shown on the Connect permissions page and transaction details.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectIdentityInfo {
    /// Display name of the identity whose profile/key is shared with the app.
    pub shared_name: String,
    /// Optional `$handle` for the active account when distinct from `shared_name`.
    pub shared_handle: Option<String>,
    /// Compressed pubkey of the shared/presented identity.
    pub shared_key: String,
    /// Optional avatar image data URL for the shared identity.
    pub shared_avatar: Option<String>,
    /// Display name of the selected issuer identity.
    pub issuer_name: String,
    /// Compressed pubkey of the selected issuer identity.
    pub issuer_key: String,
    /// Whether issuance is signed (`true`) or unsigned (`false`).
    pub signs_issuance: bool,
}

impl ConnectIdentityInfo {
    pub fn issuer_is_shared(&self) -> bool {
        self.issuer_key.eq_ignore_ascii_case(&self.shared_key)
    }

    pub fn heading_label(&self) -> &'static str {
        if self.issuer_is_shared() {
            if self.signs_issuance {
                "Sharing & issuing identity"
            } else {
                "Sharing identity (unsigned issuance)"
            }
        } else {
            "Sharing identity"
        }
    }
}

/// Resolve which wallet identity is currently sharing profile info and issuing for connected apps.
pub fn resolve_connect_identity(
    services: &crate::state::AppServices,
) -> Option<ConnectIdentityInfo> {
    let summary = services.current_session_summary()?;
    let pub_view = services.list_public_identities_view(&summary);
    let own_prof = services.account_profile_for(
        &summary.chain,
        summary.account_index,
        &summary.identity_key,
    );
    let raw_handle = handcash_primitives::vault::sanitize_vault_handle(&summary.handle);
    let formatted_handle = if raw_handle.is_empty() {
        None
    } else if raw_handle.starts_with('$') {
        Some(raw_handle)
    } else {
        Some(format!("${raw_handle}"))
    };

    let presented_row = pub_view
        .presented_key
        .as_deref()
        .and_then(|pk| {
            pub_view
                .rows
                .iter()
                .find(|r| r.identity_key.eq_ignore_ascii_case(pk))
        })
        .or_else(|| pub_view.rows.iter().find(|r| r.is_presented))
        .or_else(|| {
            pub_view
                .rows
                .iter()
                .find(|r| r.identity_key.eq_ignore_ascii_case(&summary.identity_key))
        });

    let issuer_row = pub_view
        .rows
        .iter()
        .find(|r| r.is_selected_issuer)
        .or_else(|| {
            pub_view
                .rows
                .iter()
                .find(|r| r.identity_key.eq_ignore_ascii_case(&pub_view.selected_issuer))
        });

    let fallback_account_name = format!("Account #{}", summary.account_index + 1);

    let shared_key = presented_row
        .map(|r| r.identity_key.clone())
        .filter(|k| !k.trim().is_empty())
        .unwrap_or_else(|| summary.identity_key.clone());
    let shared_name = presented_row
        .and_then(|r| r.name.clone())
        .filter(|s| !s.trim().is_empty())
        .or_else(|| own_prof.as_ref().map(|p| p.name.clone()).filter(|s| !s.trim().is_empty()))
        .or_else(|| formatted_handle.clone())
        .unwrap_or_else(|| fallback_account_name.clone());
    let shared_handle = formatted_handle.filter(|h| !h.eq_ignore_ascii_case(&shared_name));
    let shared_avatar = presented_row
        .and_then(|r| r.image_data_url.clone())
        .or_else(|| own_prof.as_ref().and_then(|p| p.image_data_url.clone()));

    let issuer_key = issuer_row
        .map(|r| r.identity_key.clone())
        .filter(|k| !k.trim().is_empty())
        .unwrap_or_else(|| {
            if !pub_view.selected_issuer.trim().is_empty() {
                pub_view.selected_issuer.clone()
            } else {
                shared_key.clone()
            }
        });
    let issuer_name = issuer_row
        .and_then(|r| r.name.clone())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            if issuer_key.eq_ignore_ascii_case(&shared_key) {
                shared_name.clone()
            } else {
                fallback_account_name.clone()
            }
        });

    Some(ConnectIdentityInfo {
        shared_name,
        shared_handle,
        shared_key,
        shared_avatar,
        issuer_name,
        issuer_key,
        signs_issuance: pub_view.signs_issuance,
    })
}

/// Summary of one saved legacy import source for `ImportSourceView`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportedSourceView {
    pub id: String,
    pub kind: ImportSourceKind,
    pub label: String,
    pub handle: Option<String>,
    pub cash_sats: u64,
    pub item_count: usize,
    pub pending_sweep_items: usize,
    pub has_scan: bool,
    pub scan_complete: bool,
    pub last_sweep_summary: Option<String>,
}

/// TS `profileFingerprint` (`src/wallet/issuerTrust.ts`).
#[derive(Clone, Debug, PartialEq)]
pub struct ProfileFingerprintData {
    pub hue: u32,
    pub cells: [bool; 25],
    pub short: String,
}

pub fn profile_fingerprint(id: &str) -> ProfileFingerprintData {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(id.as_bytes());
    let bit = |i: usize| (digest[1 + (i >> 3)] >> (i & 7)) & 1 == 1;
    let mut cells = [false; 25];
    for row in 0..5 {
        for col in 0..5usize {
            cells[row * 5 + col] = bit(row * 3 + col.min(4 - col));
        }
    }
    let hue = ((digest[0] as f64) / 256.0 * 360.0).round() as u32;
    let chars: Vec<char> = id.chars().collect();
    let short = if chars.len() > 12 {
        format!(
            "{}…{}",
            chars[..6].iter().collect::<String>(),
            chars[chars.len() - 4..].iter().collect::<String>()
        )
    } else {
        id.to_string()
    };
    ProfileFingerprintData { hue, cells, short }
}

/// Convert HSL (hue in degrees 0..360, s/l in 0..100) to `#rrggbb` hex so inline SVGs
/// render identically across `resvg`/`usvg`, `aeon-native`, and WebViews.
pub fn hsl_to_hex(hue_deg: u32, sat_pct: f64, light_pct: f64) -> String {
    let h = (hue_deg % 360) as f64;
    let s = (sat_pct / 100.0).clamp(0.0, 1.0);
    let l = (light_pct / 100.0).clamp(0.0, 1.0);
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = l - c / 2.0;
    let (r1, g1, b1) = match h as u32 {
        0..=59 => (c, x, 0.0),
        60..=119 => (x, c, 0.0),
        120..=179 => (0.0, c, x),
        180..=239 => (0.0, x, c),
        240..=299 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let to_u8 = |v: f64| ((v + m).clamp(0.0, 1.0) * 255.0).round() as u8;
    format!("#{:02x}{:02x}{:02x}", to_u8(r1), to_u8(g1), to_u8(b1))
}

/// Deterministic `(plate_hex, ink_hex)` palette matching `ProfileIdenticon`.
pub fn identicon_colors(hue: u32) -> (String, String) {
    (hsl_to_hex(hue, 48.0, 91.0), hsl_to_hex(hue, 62.0, 40.0))
}

pub fn parse_positive_fiat(raw: &str) -> Option<f64> {
    let mut s = raw.trim();
    if let Some(first) = s.chars().next() {
        if matches!(
            first,
            '$' | '€' | '£' | '¥' | '₹' | '₩' | '₽' | '₺' | '₴' | '₫' | '฿' | '₱' | '₦' | '₪' | '¢'
        ) {
            s = s[first.len_utf8()..].trim_start();
        }
    }
    let normalized = crate::multicoin::normalize_decimal_input(s)?;
    normalized
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v > 0.0)
}

/// Strictly follows AGENTS.md authenticity order:
/// only complete BRC-150 proofs display as verified; indexer/marker claims stay `unproven`.
pub fn authenticity_display(status: &str) -> (&'static str, &'static str) {
    match status.trim().to_ascii_lowercase().as_str() {
        "brc150" | "proven_brc150" | "brc156" => ("Verified · 1sat", "brc150"),
        "verifying" | "pending" => ("Verifying…", "verifying"),
        "invalid" => ("Cannot be verified", "unproven"),
        _ => ("Unverified identity", "unproven"),
    }
}

/// An item is ready to display when it has a verified BRC-150 proof, artwork, attribution/metadata,
/// or a non-empty name. Completely empty unscanned placeholders stay hidden behind the pending counter.
pub fn is_item_ready_for_display(
    item: &handcash_storage::ItemCardRow,
    snap: &crate::state::WalletSnapshot,
) -> bool {
    if authenticity_display(&item.authenticity_status).1 == "brc150" {
        return true;
    }
    if item.art_blob_hash.is_some() {
        return true;
    }
    if snap
        .item_art
        .get(&item.outpoint)
        .is_some_and(|src| !src.trim().is_empty())
    {
        return true;
    }
    if item
        .issuer_key
        .as_deref()
        .is_some_and(|k| !k.trim().is_empty())
    {
        return true;
    }
    if snap.item_meta.get(&item.outpoint).is_some_and(|m| {
        m.signer.is_some()
            || m.app.is_some()
            || m.collection_id.is_some()
            || m.content.is_some()
    }) {
        return true;
    }
    !item.name.trim().is_empty()
}

/// Whether `item` is still awaiting its initial background BRC-150 / artwork scan.
/// Items that are already displayable or that have already been attempted by the scanner
/// (carrying a non-placeholder `authenticity_reason` or `invalid` status) are no longer
/// counted as pending scan, preventing the banner from getting stuck on unprovable rows.
pub fn is_item_pending_scan(
    item: &handcash_storage::ItemCardRow,
    snap: &crate::state::WalletSnapshot,
) -> bool {
    if is_item_ready_for_display(item, snap) {
        return false;
    }
    let status = item.authenticity_status.trim();
    if status.eq_ignore_ascii_case("invalid") {
        return false;
    }
    if status.eq_ignore_ascii_case("pending") || status.eq_ignore_ascii_case("verifying") {
        return true;
    }
    matches!(
        item.authenticity_reason.as_deref().map(str::trim),
        None | Some("")
            | Some("pending")
            | Some("verifying")
            | Some("imported_brc38")
            | Some("overlay_hydrating")
            | Some("replayed_custody_journal")
    )
}

/// Total items still awaiting background scan: unattempted unready rows in the loaded snapshot
/// plus any unloaded rows beyond the snapshot page cap.
pub fn pending_scan_count_for_snapshot(snap: &crate::state::WalletSnapshot) -> u64 {
    let pending_in_snap = snap
        .items
        .iter()
        .filter(|item| is_item_pending_scan(item, snap))
        .count() as u64;
    let unloaded = snap.items_total.saturating_sub(snap.items.len() as u64);
    pending_in_snap.saturating_add(unloaded)
}

/// Derive a standalone 2-of-3 BRC-140 slice set from a mnemonic when `CreateKeysBackupPanel`
/// is rendered outside an unlocked `AppServices` context.
pub fn issue_brc140_set_from_mnemonic(
    mnemonic: &str,
) -> Result<handcash_primitives::brc140::Brc140IssuedSet, String> {
    use handcash_primitives::brc140::{
        create_brc140_shares, BRC140_DEFAULT_THRESHOLD, BRC140_DEFAULT_TOTAL,
    };
    use handcash_primitives::keys::MnemonicScheme;
    let unlocked = handcash_primitives::vault::restore_vault_from_mnemonic(
        "",
        mnemonic,
        "",
        "temp-brc140-preview-wrap",
        "main",
        MnemonicScheme::Brc157,
    )
    .map_err(|e| e.to_string())?;
    let split = create_brc140_shares(
        unlocked.master.key_hex(),
        BRC140_DEFAULT_THRESHOLD,
        BRC140_DEFAULT_TOTAL,
    )
    .map_err(|e| e.to_string())?;
    Ok(handcash_primitives::brc140::Brc140IssuedSet {
        threshold: split.threshold,
        total_shares: split.total_shares,
        shares: split.shares.clone(),
        integrity: split.integrity.clone(),
        issued_at: crate::state::now_ms(),
        origin: "issued".into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn friend(id: &str, label: &str, handle: Option<&str>, ik: &str) -> crate::state::FriendRecord {
        crate::state::FriendRecord {
            id: id.into(),
            label: label.into(),
            identity_key: ik.into(),
            created_at: 0,
            handle: handle.map(str::to_string),
            messagebox: None,
        }
    }

    #[test]
    fn match_send_friends_browses_filters_and_excludes_exact() {
        let alice_ik = format!("02{}", "a".repeat(64));
        let bob_ik = format!("03{}", "b".repeat(64));
        let friends = vec![
            friend("1", "Alice Smith", Some("$alice"), &alice_ik),
            friend("2", "Bob", None, &bob_ik),
        ];
        assert!(match_send_friends(&friends, "", false, 5).is_empty());
        assert_eq!(match_send_friends(&friends, "", true, 5).len(), 2);
        assert_eq!(match_send_friends(&friends, "$", false, 5).len(), 2);
        assert_eq!(match_send_friends(&friends, "ali", false, 5).len(), 1);
        assert_eq!(match_send_friends(&friends, "03bbb", false, 5).len(), 1);
        assert!(match_send_friends(&friends, "$alice", false, 5).is_empty());
        assert!(match_send_friends(&friends, &bob_ik, false, 5).is_empty());
        assert_eq!(send_friend_target(&friends[0]), "$alice");
        assert_eq!(send_friend_subtitle(&friends[0]), "$alice");
        assert_eq!(send_friend_target(&friends[1]), bob_ik);
    }

    #[test]
    fn normalize_bnt_handle_needle_strips_prefixes_and_home_domain() {
        assert_eq!(normalize_bnt_handle_needle("@brandonc@handcash.io"), "brandonc");
        assert_eq!(normalize_bnt_handle_needle("brandonc@handcash.io"), "brandonc");
        assert_eq!(normalize_bnt_handle_needle("$brandonc@handcash.io"), "brandonc");
        assert_eq!(normalize_bnt_handle_needle("@$brandonc@handcash.io"), "brandonc");
        assert_eq!(normalize_bnt_handle_needle("  @BrandonC@HandCash.IO  "), "brandonc");
        assert_eq!(normalize_bnt_handle_needle("$brandonc"), "brandonc");
        assert_eq!(normalize_bnt_handle_needle("@brandonc"), "brandonc");
        assert_eq!(normalize_bnt_handle_needle("brandonc"), "brandonc");
        assert_eq!(normalize_bnt_handle_needle("@alice@example.com"), "alice@example.com");
        assert_eq!(normalize_bnt_handle_needle("@handcash.io"), "");
    }

    #[test]
    fn resolve_bnt_recipient_normalizes_paymail_and_handles() {
        let dir = std::env::temp_dir().join(format!(
            "hc-bnt-paymail-{}-{}",
            std::process::id(),
            crate::state::now_ms()
        ));
        let svc = crate::state::AppServices::open_in(dir.clone(), true).unwrap();
        let (mut summary, _) = svc.create_vault("brandonc", "Pass1234!", "test").unwrap();
        let self_ik = summary.identity_key.to_ascii_lowercase();

        // Self-handle matching across handle and paymail formats.
        for input in [
            "@brandonc@handcash.io",
            "brandonc@handcash.io",
            "$brandonc@handcash.io",
            "@$brandonc@handcash.io",
            "  @BrandonC@HandCash.IO  ",
            "$brandonc",
            "@brandonc",
        ] {
            assert_eq!(
                resolve_bnt_recipient_key(&svc, &summary, input).unwrap(),
                self_ik,
                "self-handle failed for {input}"
            );
        }

        // Self-handle also matches when summary.handle itself is stored as paymail/BRC-169.
        summary.handle = "@brandonc@handcash.io".to_string();
        assert_eq!(
            resolve_bnt_recipient_key(&svc, &summary, "brandonc@handcash.io").unwrap(),
            self_ik
        );
        assert_eq!(
            resolve_bnt_recipient_key(&svc, &summary, "$brandonc").unwrap(),
            self_ik
        );

        // Friend handle matching across handle and paymail formats.
        let friend_ik = handcash_primitives::keys::SecretKeyBytes::random()
            .public_key_hex()
            .unwrap()
            .to_ascii_lowercase();
        let _ = svc
            .add_verified_handle_friend(&friend_ik, "alice", "$alice", None)
            .unwrap();
        for input in [
            "@alice@handcash.io",
            "alice@handcash.io",
            "$alice@handcash.io",
            "$alice",
            "@alice",
        ] {
            assert_eq!(
                resolve_bnt_recipient_key(&svc, &summary, input).unwrap(),
                friend_ik,
                "friend-handle failed for {input}"
            );
        }

        // Mutable label spoofing via paymail format must still be rejected.
        let spoof_ik = handcash_primitives::keys::SecretKeyBytes::random()
            .public_key_hex()
            .unwrap()
            .to_ascii_lowercase();
        let _ = svc.add_friend(&spoof_ik, Some("charlie")).unwrap();
        assert!(resolve_bnt_recipient_key(&svc, &summary, "charlie@handcash.io").is_err());
        assert!(resolve_bnt_recipient_key(&svc, &summary, "@charlie@handcash.io").is_err());
        assert!(resolve_bnt_recipient_key(&svc, &summary, "@handcash.io").is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn blank_and_legacy_wallet_placeholder_handles_never_render_dollar_wallet() {
        let dir_blank = std::env::temp_dir().join(format!(
            "hc-placeholder-blank-{}-{}",
            std::process::id(),
            crate::state::now_ms()
        ));
        let _ = std::fs::create_dir_all(&dir_blank);
        let svc_blank = crate::state::AppServices::open_in(dir_blank.clone(), false).unwrap();
        svc_blank.set_network_disabled(true);
        let (sum_blank, _, _) = svc_blank.create_vault_onboard("", "main").unwrap();
        assert_eq!(sum_blank.handle, "");
        assert_eq!(sum_blank.toolbox_db_name, "handcash-brc100-main-wallet");
        let info_blank = resolve_connect_identity(&svc_blank).unwrap();
        assert_eq!(info_blank.shared_handle, None);
        assert!(!info_blank.shared_name.eq_ignore_ascii_case("$wallet"));
        let _ = std::fs::remove_dir_all(&dir_blank);

        // Existing legacy vault that stored "wallet" as its handle must also be treated as having no handle.
        let dir_legacy = std::env::temp_dir().join(format!(
            "hc-placeholder-legacy-{}-{}",
            std::process::id(),
            crate::state::now_ms()
        ));
        let _ = std::fs::create_dir_all(&dir_legacy);
        let svc_legacy = crate::state::AppServices::open_in(dir_legacy.clone(), false).unwrap();
        svc_legacy.set_network_disabled(true);
        let (sum_legacy, _, _) = svc_legacy.create_vault_onboard("wallet", "main").unwrap();
        assert_eq!(sum_legacy.handle, "");
        assert_eq!(sum_legacy.toolbox_db_name, "handcash-brc100-main-wallet");
        let info_legacy = resolve_connect_identity(&svc_legacy).unwrap();
        assert_eq!(info_legacy.shared_handle, None);
        assert!(!info_legacy.shared_name.eq_ignore_ascii_case("$wallet"));
        let mut synthetic = sum_legacy.clone();
        synthetic.handle = "wallet".to_string();
        assert_eq!(crate::machines::session_to_wallet_profile(&synthetic).handle, "");
        assert!(resolve_bnt_recipient_key(&svc_legacy, &synthetic, "$wallet").is_err());
        let _ = std::fs::remove_dir_all(&dir_legacy);
    }
}
