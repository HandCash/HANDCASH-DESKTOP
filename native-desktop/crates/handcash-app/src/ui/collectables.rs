// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! 1:1 port of HandCash Desktop collectables & assets surfaces:
//! - `src/components/InventoryPanel.tsx`
//! - `src/components/CollectionViewToggle.tsx`
//! - `src/components/CollectableVerifyMark.tsx`
//! - `src/components/IssuerIdentityMark.tsx` (+ `AssetIssuers.tsx`)
//! - `src/components/CollectFacepile.tsx`
//! - `src/components/CollectableDetailsPanel.tsx`
//! - `src/components/SendCollectablePanel.tsx`
//! - `src/components/BurnAssetPanel.tsx`

use crate::icons::{
    CheckIcon, CollectablesIcon, CopyIcon, ExpandMoreIcon, FireIcon, SendIcon,
    VerifiedIcon, ViewGridIcon, ViewListIcon, WarningIcon,
};
use crate::machines::{classify_recipient, CollectionView, NavChild, RecipientKind, ToastNotice};
use crate::state::{copy_to_clipboard, truncate_mid, AppServices, WalletSnapshot};
use crate::ui::chrome::{ActionIcon, ActionTone, DockActionSpec, DockSpec, DockTrigger};
use crate::ui::primitives::{
    profile_fingerprint, MiddleEllipsisName, ProfileFingerprint, ProfileIdenticon,
    SignerFingerprint,
};
use crate::ui::EmptyState;
use crate::ui::artwork::{ArtworkImage, SharedArtworkImage, SharedArtworkSrc};
use crate::ui::collectables_extra::{
    bnt_asset_view_from_snapshot, AssetHistoryList, BntAssetView, DeferredModelViewer,
    ItemHistoryEventView, TokenShelf,
};
use aeon_dioxus::use_aeon_machine;
use base64::Engine as _;
use dioxus::prelude::*;
use handcash_machines::asset_burn_ui::{
    AssetBurnUiEvent, AssetBurnUiMachine, AssetBurnUiState,
};
use handcash_machines::asset_send::{AssetSendEvent, AssetSendMachine, AssetSendState};
use handcash_machines::async_action::{AsyncActionEvent, AsyncActionMachine, AsyncActionState};
use handcash_storage::ItemCardRow;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

pub use crate::ui_helpers::authenticity_display;

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|v| !v.is_empty())
}

/// `toLocaleString()` for sat counts.
fn group_thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn toast_copy(mut toast: Signal<Option<ToastNotice>>, title: &str, value: &str) {
    match copy_to_clipboard(value) {
        Ok(()) => toast.set(Some(ToastNotice {
            title: title.to_string(),
            body: Some(truncate_mid(value, 12)),
            tone: "success",
        })),
        Err(e) => toast.set(Some(ToastNotice {
            title: "Copy failed".into(),
            body: Some(e),
            tone: "error",
        })),
    }
}

/// 1:1 port of `src/components/CollectionViewToggle.tsx`.
#[component]
pub fn CollectionViewToggle(mut view: Signal<CollectionView>) -> Element {
    let services = use_context::<Arc<AppServices>>();
    let cur = *view.read();
    let svc_list = Arc::clone(&services);
    let svc_grid = Arc::clone(&services);

    rsx! {
        div { class: "collection-view-toggle", role: "group", aria_label: "View",
            button {
                r#type: "button",
                class: "wallet-nav-chrome-btn collection-view-btn",
                aria_label: "List view",
                aria_pressed: cur == CollectionView::List,
                title: "List",
                "data-active": if cur == CollectionView::List { Some("true") } else { None },
                onclick: move |_| { crate::sound::click();
                    view.set(CollectionView::List);
                    svc_list.save_collection_view(CollectionView::List);
                },
                ViewListIcon { size: 16 }
            }
            button {
                r#type: "button",
                class: "wallet-nav-chrome-btn collection-view-btn",
                aria_label: "Grid view",
                aria_pressed: cur == CollectionView::Grid,
                title: "Grid",
                "data-active": if cur == CollectionView::Grid { Some("true") } else { None },
                onclick: move |_| { crate::sound::click();
                    view.set(CollectionView::Grid);
                    svc_grid.save_collection_view(CollectionView::Grid);
                },
                ViewGridIcon { size: 16 }
            }
        }
    }
}

/// 1:1 port of `src/components/CollectableVerifyMark.tsx`.
#[component]
pub fn CollectableVerifyMark(authenticity_status: String) -> Element {
    let (_, tone) = authenticity_display(&authenticity_status);
    if tone != "brc150" {
        return rsx! {};
    }
    rsx! {
        span {
            class: "collectable-verify-mark collectable-verify-mark--done",
            aria_label: "Verified 1sat",
            title: "Verified · 1sat",
            CheckIcon { size: 10 }
        }
    }
}

// ---------------------------------------------------------------------------
// Issuer identity (IssuerIdentityMark.tsx / AssetIssuers.tsx)
// ---------------------------------------------------------------------------

/// TS `IssuerView`: who issued an asset — BAP profile, signing key, or unsigned claim.
#[derive(Clone, Debug, PartialEq)]
pub struct IssuerView {
    pub identity_key: String,
    pub label: String,
    /// TS `issuerViewState`: listed | imitation | shared-name | verified | unconfirmed | key | claim.
    pub state: &'static str,
    pub profile_id: Option<String>,
    pub image_url: Option<String>,
    pub issuer_attested: bool,
}

/// Plain-English explanation + actionable fix for issuer trust caution badges (`imitation` / `shared-name`).
pub fn issuer_caution_explanation(state: &str, label: &str) -> Option<(&'static str, &'static str, String)> {
    match state {
        "imitation" => Some((
            "Unverified look-alike",
            "Looks like a verified issuer",
            format!(
                "“{label}” reads like a HandCash-verified issuer, but its Profile ID does not match. Compare the Profile ID above to verify who minted these items. If this is your own identity, rename it in Identity to clear this warning."
            ),
        )),
        "shared-name" => Some((
            "Duplicate name",
            "Name shared with another identity",
            format!(
                "Another identity on this device also uses the name “{label}” under a different Profile ID. Compare the Profile ID above to tell them apart. If both are yours, rename or remove the duplicate profile in Identity to clear this notice."
            ),
        )),
        _ => None,
    }
}

impl IssuerView {
    /// TS `issuerTrustNote` + `issuerViewTitle`.
    pub(crate) fn title(&self) -> String {
        match self.profile_id {
            Some(ref id) => {
                let head = if self.state == "unconfirmed" {
                    format!("Profile ID {id}")
                } else {
                    format!("{} · Profile ID {id}", self.label)
                };
                let note = match self.state {
                    "unconfirmed" => "No identity package on this device proves this signer speaks for the profile ID, so its name and image stay hidden.",
                    "listed" => "Verified by HandCash.",
                    "imitation" => "Not verified. Its name reads like a HandCash-verified issuer under a different profile ID — compare the profile ID.",
                    "shared-name" => "Not verified. Another identity on this device uses the same name — compare the profile ID, or rename the duplicate in Identity.",
                    _ => "Its identity package proves the signer. Not on HandCash’s verified list; compare the profile ID.",
                };
                format!("{head} · {note}")
            }
            None if self.issuer_attested => format!("Signed by {}", self.identity_key),
            None => format!("Unsigned issuer claim {}", self.identity_key),
        }
    }
}

/// TS `useIssuerView` for one asset: issuer key (or Sigma signer) resolved against known profiles,
/// BAP packages, identity cards, and HandCash's signed verified-issuer list.
fn issuer_view_for(
    item: &ItemCardRow,
    snap: &WalletSnapshot,
    services: &AppServices,
    chain: &str,
) -> Option<IssuerView> {
    let meta = snap.item_meta.get(&item.outpoint);
    let attested = meta.is_some_and(|m| m.issuer_attested);
    let bap_id = non_empty(meta.and_then(|m| m.bap_id.as_deref()));
    if let Some(key) = item.issuer_key.as_deref().and_then(handcash_engine::collectables::normalize_issuer) {
        let resolved = services.resolve_issuer_display(chain, &key, bap_id, attested);
        return Some(IssuerView {
            identity_key: resolved.identity_key,
            label: resolved.label,
            state: resolved.state,
            profile_id: resolved.profile_id,
            image_url: resolved.image_url,
            issuer_attested: resolved.issuer_attested,
        });
    }
    // Legacy HandCash cloud-minted items carry a Sigma BSM address + MAP app name (no BRC-247 pubkey).
    let signer = non_empty(meta.and_then(|m| m.signer.as_deref()))?;
    let app = non_empty(meta.and_then(|m| m.app.as_deref()));
    Some(IssuerView {
        identity_key: signer.to_string(),
        label: app
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("Signed · {}", truncate_mid(signer, 10))),
        state: if attested { "key" } else { "claim" },
        profile_id: None,
        image_url: None,
        issuer_attested: attested,
    })
}

/// 1:1 port of `IssuerTrustBadge`: the checkmark or caution after an issuer name.
#[component]
pub fn IssuerTrustBadge(state: &'static str) -> Element {
    match state {
        "listed" => rsx! {
            span {
                class: "issuer-trust-badge",
                "data-aeon-part": "issuer-trust",
                "data-aeon-state": state,
                role: "img",
                aria_label: "Verified by HandCash",
                VerifiedIcon { size: 15 }
            }
        },
        "imitation" | "shared-name" => rsx! {
            span {
                class: "issuer-trust-badge",
                "data-aeon-part": "issuer-trust",
                "data-aeon-state": state,
                role: "img",
                aria_label: if state == "imitation" { "Looks like a verified issuer" } else { "Name shared with another identity" },
                WarningIcon { size: 15 }
            }
        },
        _ => rsx! {},
    }
}

/// 1:1 port of `src/components/IssuerIdentityMark.tsx`.
#[component]
pub fn IssuerIdentityMark(view: IssuerView, #[props(default)] class: Option<String>) -> Element {
    let class = match class {
        Some(c) => format!("identity-pill {c}"),
        None => "identity-pill".to_string(),
    };
    let title = view.title();
    let short = view
        .profile_id
        .as_deref()
        .filter(|_| matches!(view.state, "listed" | "imitation" | "shared-name" | "verified"))
        .map(|id| profile_fingerprint(id).short);
    rsx! {
        span {
            class: "{class}",
            "data-aeon-part": "issuer",
            "data-aeon-state": view.state,
            title: "{title}",
            if let Some(ref src) = view.image_url {
                span { class: "identity-pill-lead",
                    ArtworkImage { class: "identity-pill-image", src: src.clone(), width: 16, height: 16 }
                }
            } else if let Some(ref id) = view.profile_id {
                span { class: "identity-pill-lead",
                    ProfileIdenticon { id: id.clone(), size: 10 }
                }
            }
            span { class: "identity-pill-label", "{view.label}" }
            IssuerTrustBadge { state: view.state }
            if let Some(short) = short {
                span { class: "identity-pill-id mono", "{short}" }
            }
        }
    }
}

const ISSUERS_SHOWN: usize = 3;

/// 1:1 port of `src/components/AssetIssuers.tsx`.
#[component]
fn AssetIssuers(views: Vec<IssuerView>) -> Element {
    let mut seen = BTreeSet::new();
    let views: Vec<IssuerView> = views
        .into_iter()
        .filter(|v| seen.insert(v.identity_key.to_ascii_lowercase()))
        .collect();
    if views.is_empty() {
        return rsx! {};
    }
    let hidden = views.len().saturating_sub(ISSUERS_SHOWN);
    rsx! {
        span {
            class: "asset-issuers",
            "data-aeon-part": "asset-issuers",
            "data-aeon-state": if hidden > 0 { "overflow" } else { "all" },
            for view in views.into_iter().take(ISSUERS_SHOWN) {
                IssuerIdentityMark { key: "{view.identity_key}", view }
            }
            if hidden > 0 {
                span { class: "asset-issuers-more", "+{hidden} more" }
            }
        }
    }
}

const FACE_LIMIT: usize = 4;

/// Exact width (px) for `n` overlapped 36px faces (20px overlap = 16px step + 4px padding).
pub(crate) fn facepile_width_px(face_count: usize) -> usize {
    let n = face_count.min(FACE_LIMIT);
    if n == 0 {
        0
    } else {
        36 + (n - 1) * 16 + 4
    }
}

/// Arc-shared facepile entries so Dioxus props diff is O(1) pointer equality
/// instead of cloning and memcmp'ing 120+ base64 data URIs on every shelf toggle.
#[derive(Clone, Debug)]
struct FacepileList(Arc<Vec<(String, Option<SharedArtworkSrc>)>>);

impl PartialEq for FacepileList {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0) || *self.0 == *other.0
    }
}

/// 1:1 port of `src/components/CollectFacepile.tsx`.
#[component]
fn CollectFacepile(faces: FacepileList) -> Element {
    let limited = &faces.0[..faces.0.len().min(FACE_LIMIT)];
    let deck_w = facepile_width_px(limited.len());
    let deck_style = format!(
        "width: {deck_w}px; min-width: {deck_w}px; max-width: {deck_w}px; height: 40px;"
    );
    rsx! {
        span { class: "collect-facepile", style: "{deck_style}", "aria-hidden": "true",
            for (idx, (outpoint, image)) in limited.iter().enumerate() {
                {
                    let face_style = if idx == 0 {
                        format!("margin-left: 0px; z-index: {};", FACE_LIMIT - idx)
                    } else {
                        format!("margin-left: -20px; z-index: {};", FACE_LIMIT - idx)
                    };
                    rsx! {
                        span { key: "{outpoint}", class: "collect-facepile-face", style: "{face_style}",
                            if let Some(src) = image {
                                SharedArtworkImage { src: src.clone(), width: 36, height: 36 }
                            } else {
                                span { class: "collectable-media-fallback", "aria-hidden": "true",
                                    CollectablesIcon { size: 16 }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// InventoryPanel.tsx
// ---------------------------------------------------------------------------

fn trace_collect_select(msg: &str) {
    eprintln!("[collect-select] {msg}");
    let dir = std::env::var_os("XDG_STATE_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".local/state"))
        })
        .map(|base| base.join("handcash"));
    if let Some(dir) = dir {
        let _ = std::fs::create_dir_all(&dir);
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("collect-select-trace.log"))
        {
            use std::io::Write;
            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0);
            let _ = writeln!(file, "{ts} {msg}");
        }
    }
}

/// Collect's select box, 1:1 port of `src/components/SelectionCheckbox.tsx`.
#[component]
pub(crate) fn CollectSelect(
    checked: bool,
    disabled: bool,
    #[props(default)] mixed: bool,
    label: String,
    class: &'static str,
    on_change: EventHandler<bool>,
) -> Element {
    rsx! {
        label {
            class: "collect-select {class}",
            title: "{label}",
            "data-state": if mixed { "indeterminate" } else if checked { "checked" } else { "unchecked" },
            "data-checked": if checked { Some("") } else { None },
            onclick: move |evt| { crate::sound::click();
                trace_collect_select(&format!("label.onclick class={class} checked={checked} mixed={mixed} disabled={disabled}"));
                evt.stop_propagation();
            },
            input {
                r#type: "checkbox",
                checked: checked,
                disabled: disabled,
                "indeterminate": if mixed { Some("") } else { None },
                aria_label: "{label}",
                aria_checked: if mixed { "mixed" } else if checked { "true" } else { "false" },
                onchange: move |evt| {
                    trace_collect_select(&format!("input.onchange class={class} checked={checked} mixed={mixed} disabled={disabled} val={}", evt.value()));
                    if !disabled {
                        on_change.call(!checked);
                    }
                },
            }
            span { "aria-hidden": "true",
                if mixed {
                    "−"
                } else if checked {
                    CheckIcon { size: 11 }
                }
            }
        }
    }
}

fn selection_dock_spec(count: usize) -> Option<DockSpec> {
    if count == 0 {
        return None;
    }
    Some(DockSpec::three(
        "Selected collectables",
        DockActionSpec::new(
            "cancel-selection",
            "Cancel",
            ActionTone::Danger,
            ActionIcon::Close,
        ),
        DockActionSpec::new_owned(
            "burn-selected",
            format!("Burn ({count})"),
            ActionTone::Danger,
            ActionIcon::Fire,
        )
        .title_owned(format!("Burn {count} collectables")),
        DockActionSpec::new_owned(
            "send-selected",
            format!("Send ({count})"),
            ActionTone::Primary,
            ActionIcon::Send,
        )
        .title_owned(format!("Send {count} collectables")),
    ))
}

fn set_outpoint_selected(
    mut selected: Signal<BTreeSet<String>>,
    dock_spec: Option<Signal<Option<DockSpec>>>,
    outpoint: &str,
    on: bool,
) {
    let mut next = selected.read().clone();
    if on {
        next.insert(outpoint.to_string());
    } else {
        next.remove(outpoint);
    }
    let count = next.len();
    trace_collect_select(&format!("set_outpoint_selected on={on} count={count} has_dock={}", dock_spec.is_some()));
    selected.set(next);
    if let Some(mut dock) = dock_spec {
        let desired = selection_dock_spec(count);
        if *dock.peek() != desired {
            dock.set(desired);
        }
    }
}

/// One shelf per issuer identity (verified issuer profile -> signer -> app -> collection -> unverified key).
/// Keyed by stable outpoint IDs rather than positional `snap.items` indices (`HC-S42-01`).
struct IdentityShelf {
    key: String,
    collections: Vec<(String, String, Vec<String>)>,
    loose: Vec<String>,
    bnt_tokens: Vec<BntAssetView>,
    bnt_items: Vec<BntAssetView>,
    faces: FacepileList,
    fingerprint_id: Option<String>,
    avatar_url: Option<SharedArtworkSrc>,
    label: String,
    /// TS `issuerViewState` for the trust badge.
    trust_state: &'static str,
    /// Hover title on the shelf name.
    title: String,
    items: Arc<Vec<String>>,
    quantity_label: String,
}

/// Cached grouped inventory shared across tab switches and background computation.
struct GroupedInventory {
    filtered_empty: bool,
    pending_scan_count: u64,
    visible_outpoints: Vec<String>,
    shelves: Vec<IdentityShelf>,
    ungrouped: Vec<String>,
    ungrouped_bnt: Vec<BntAssetView>,
}

fn sample_art_hash(art: &str, h: &mut std::collections::hash_map::DefaultHasher) {
    use std::hash::Hash;
    let b = art.as_bytes();
    b.len().hash(h);
    if b.len() <= 256 {
        b.hash(h);
    } else {
        b[..64].hash(h);
        let mid = b.len() / 2;
        b[mid - 32..mid + 32].hash(h);
        b[b.len() - 64..].hash(h);
    }
}

fn group_input_fingerprint(snap: &WalletSnapshot) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    snap.items.len().hash(&mut h);
    snap.items_total.hash(&mut h);
    snap.item_meta.len().hash(&mut h);
    snap.item_art.len().hash(&mut h);
    for item in snap.items.iter() {
        item.outpoint.hash(&mut h);
        item.origin_outpoint.hash(&mut h);
        item.name.hash(&mut h);
        item.issuer_key.hash(&mut h);
        item.authenticity_status.hash(&mut h);
        if let Some(m) = snap.item_meta.get(&item.outpoint) {
            true.hash(&mut h);
            m.issuer_attested.hash(&mut h);
            m.bap_id.hash(&mut h);
            m.collection_id.hash(&mut h);
            m.app.hash(&mut h);
            m.signer.hash(&mut h);
        } else {
            false.hash(&mut h);
        }
        if let Some(art) = snap.item_art.get(&item.outpoint) {
            true.hash(&mut h);
            sample_art_hash(art.as_ref(), &mut h);
        } else {
            false.hash(&mut h);
        }
    }
    snap.bnt_assets.len().hash(&mut h);
    for a in snap.bnt_assets.iter() {
        a.asset_id.hash(&mut h);
        a.kind.hash(&mut h);
        a.mode.hash(&mut h);
        a.sym.hash(&mut h);
        a.name.hash(&mut h);
        a.dec.hash(&mut h);
        a.collection.hash(&mut h);
        a.issuers.hash(&mut h);
        a.balance.hash(&mut h);
        a.locked.hash(&mut h);
        a.outputs.hash(&mut h);
        a.authority.hash(&mut h);
        a.image_url.hash(&mut h);
    }
    h.finish()
}

struct GlobalGroupCacheEntry {
    items_arc: Arc<Vec<ItemCardRow>>,
    items_total: u64,
    meta_arc: Arc<std::collections::HashMap<String, crate::state::ItemDisplayMeta>>,
    art_arc: Arc<std::collections::HashMap<String, Arc<str>>>,
    bnt_arc: Arc<Vec<crate::bnt_native::SnapshotBntAsset>>,
    fingerprint: u64,
    chain: String,
    query: String,
    grouped: Arc<GroupedInventory>,
}

impl GlobalGroupCacheEntry {
    fn ptrs_match(&self, snap: &WalletSnapshot, chain: &str, query: &str) -> bool {
        Arc::ptr_eq(&self.items_arc, &snap.items)
            && self.items_total == snap.items_total
            && Arc::ptr_eq(&self.meta_arc, &snap.item_meta)
            && Arc::ptr_eq(&self.art_arc, &snap.item_art)
            && Arc::ptr_eq(&self.bnt_arc, &snap.bnt_assets)
            && self.chain == chain
            && self.query == query
    }
}

static GLOBAL_GROUP_CACHE: std::sync::OnceLock<std::sync::Mutex<Option<GlobalGroupCacheEntry>>> =
    std::sync::OnceLock::new();

fn lookup_global_group_cache(
    snap: &WalletSnapshot,
    chain: &str,
    query: &str,
) -> Option<Arc<GroupedInventory>> {
    let lock = GLOBAL_GROUP_CACHE.get_or_init(|| std::sync::Mutex::new(None));
    let mut guard = lock.lock().ok()?;
    let entry = guard.as_mut()?;
    if entry.ptrs_match(snap, chain, query) {
        return Some(Arc::clone(&entry.grouped));
    }
    if entry.chain != chain || entry.query != query || entry.items_total != snap.items_total {
        return None;
    }
    let fp = group_input_fingerprint(snap);
    if entry.fingerprint == fp {
        // Refresh stored Arcs so subsequent renders hit the O(1) ptr_eq fast path.
        entry.items_arc = Arc::clone(&snap.items);
        entry.meta_arc = Arc::clone(&snap.item_meta);
        entry.art_arc = Arc::clone(&snap.item_art);
        entry.bnt_arc = Arc::clone(&snap.bnt_assets);
        return Some(Arc::clone(&entry.grouped));
    }
    None
}

fn store_global_group_cache(
    snap: &WalletSnapshot,
    chain: String,
    query: String,
    grouped: Arc<GroupedInventory>,
) {
    let fingerprint = group_input_fingerprint(snap);
    let lock = GLOBAL_GROUP_CACHE.get_or_init(|| std::sync::Mutex::new(None));
    if let Ok(mut guard) = lock.lock() {
        *guard = Some(GlobalGroupCacheEntry {
            items_arc: Arc::clone(&snap.items),
            items_total: snap.items_total,
            meta_arc: Arc::clone(&snap.item_meta),
            art_arc: Arc::clone(&snap.item_art),
            bnt_arc: Arc::clone(&snap.bnt_assets),
            fingerprint,
            chain,
            query,
            grouped,
        });
    }
}

pub fn clear_global_group_cache() {
    if let Some(lock) = GLOBAL_GROUP_CACHE.get() {
        if let Ok(mut guard) = lock.lock() {
            *guard = None;
        }
    }
}

/// Lightweight projection for `group_by_identity`: skips cloning traits, extras, content,
/// item_type, sub_type, and mime_type that `collectables::group` never reads.
fn read_item_for_group(item: &ItemCardRow, snap: &WalletSnapshot) -> handcash_engine::collectables::Item {
    use handcash_engine::collectables::Item;
    use std::hash::{Hash, Hasher};
    let meta = snap.item_meta.get(&item.outpoint);
    let image_key = snap
        .item_art
        .get(&item.outpoint)
        .map(|art| {
            let b = art.as_bytes();
            let mut h = std::collections::hash_map::DefaultHasher::new();
            b.len().hash(&mut h);
            if b.len() <= 256 {
                b.hash(&mut h);
            } else {
                b[..64].hash(&mut h);
                let mid = b.len() / 2;
                b[mid - 32..mid + 32].hash(&mut h);
                b[b.len() - 64..].hash(&mut h);
            }
            format!("art:{:016x}", h.finish())
        })
        .unwrap_or_default();
    Item {
        outpoint: item.outpoint.clone(),
        origin: item.origin_outpoint.clone(),
        name: item.name.clone(),
        image_url: image_key,
        issuer: item.issuer_key.clone().unwrap_or_default(),
        issuer_attested: meta.is_some_and(|m| m.issuer_attested),
        bap_id: meta.and_then(|m| m.bap_id.clone()).unwrap_or_default(),
        collection_id: meta
            .and_then(|m| m.collection_id.clone())
            .unwrap_or_default(),
        app: meta.and_then(|m| m.app.clone()).unwrap_or_default(),
        signer: meta.and_then(|m| m.signer.clone()).unwrap_or_default(),
        proven: authenticity_display(&item.authenticity_status).1 == "brc150",
        ..Item::default()
    }
}

/// Adapt cached display metadata only; this does not read custody rows or proofs.
/// Uses an O(1) sampled art fingerprint instead of hashing or cloning full base64 data URLs.
fn read_item(item: &ItemCardRow, snap: &WalletSnapshot) -> handcash_engine::collectables::Item {
    use handcash_engine::collectables::{Item, Trait};
    use std::hash::{Hash, Hasher};
    let meta = snap.item_meta.get(&item.outpoint);
    let image_key = snap
        .item_art
        .get(&item.outpoint)
        .map(|art| {
            let b = art.as_bytes();
            let mut h = std::collections::hash_map::DefaultHasher::new();
            b.len().hash(&mut h);
            if b.len() <= 256 {
                b.hash(&mut h);
            } else {
                b[..64].hash(&mut h);
                let mid = b.len() / 2;
                b[mid - 32..mid + 32].hash(&mut h);
                b[b.len() - 64..].hash(&mut h);
            }
            format!("art:{:016x}", h.finish())
        })
        .unwrap_or_default();
    Item {
        outpoint: item.outpoint.clone(),
        origin: item.origin_outpoint.clone(),
        name: item.name.clone(),
        image_url: image_key,
        issuer: item.issuer_key.clone().unwrap_or_default(),
        issuer_attested: meta.is_some_and(|m| m.issuer_attested),
        bap_id: meta.and_then(|m| m.bap_id.clone()).unwrap_or_default(),
        collection_id: meta
            .and_then(|m| m.collection_id.clone())
            .unwrap_or_default(),
        app: meta.and_then(|m| m.app.clone()).unwrap_or_default(),
        signer: meta.and_then(|m| m.signer.clone()).unwrap_or_default(),
        content: meta.and_then(|m| m.content.clone()).unwrap_or_default(),
        item_type: meta.and_then(|m| m.item_type.clone()).unwrap_or_default(),
        sub_type: meta.and_then(|m| m.sub_type.clone()).unwrap_or_default(),
        mime_type: item.mime.clone(),
        traits: meta
            .map(|m| {
                m.traits
                    .iter()
                    .map(|(name, value)| Trait {
                        name: name.clone(),
                        value: value.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default(),
        extras: meta
            .map(|m| {
                m.extras
                    .iter()
                    .map(|(name, value)| Trait {
                        name: name.clone(),
                        value: value.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default(),
        proven: authenticity_display(&item.authenticity_status).1 == "brc150",
        ..Item::default()
    }
}

/// Identity resolution supplies display outcomes; the read model owns shelf
/// identity and prevents claims from sharing an attested publisher's shelf.
fn bnt_asset_matches(asset: &crate::bnt_native::SnapshotBntAsset, query: &str) -> bool {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return true;
    }
    q.split_whitespace().all(|term| {
        asset
            .sym
            .as_deref()
            .is_some_and(|s| s.to_ascii_lowercase().contains(term))
            || asset
                .name
                .as_deref()
                .is_some_and(|s| s.to_ascii_lowercase().contains(term))
            || asset.asset_id.to_ascii_lowercase().contains(term)
            || asset.deploy.to_ascii_lowercase().contains(term)
            || asset
                .issuers
                .iter()
                .any(|k| k.to_ascii_lowercase().contains(term))
    })
}

fn group_by_identity(
    indices: &[usize],
    bnt_indices: &[usize],
    snap: &WalletSnapshot,
    services: &AppServices,
    chain: &str,
) -> (Vec<IdentityShelf>, Vec<String>, Vec<BntAssetView>) {
    use handcash_engine::collectables::{self, Attribution, CompactAsset, Item};
    let mut resolved = BTreeMap::new();
    let mut issuer_ctx = services.issuer_display_context(chain);
    let projected: Vec<_> = indices
        .iter()
        .map(|&idx| {
            let item = &snap.items[idx];
            let mut view = read_item_for_group(item, snap);
            if let Some(key) = collectables::normalize_issuer(&view.issuer) {
                let bap_opt = non_empty(Some(&view.bap_id)).map(ToString::to_string);
                let r = issuer_ctx.resolve(&key, bap_opt.as_deref(), view.issuer_attested);
                view.attribution = match r.state {
                    "listed" | "verified" | "imitation" | "shared-name" => {
                        Some(Attribution::Verified {
                            identity_key: r.identity_key.clone(),
                            profile_id: r
                                .profile_id
                                .clone()
                                .unwrap_or_else(|| r.identity_key.clone()),
                            bap_id: non_empty(Some(&view.bap_id)).map(ToString::to_string),
                            label: r.label.clone(),
                            image_url: r.image_url.clone(),
                            listed: r.state == "listed",
                        })
                    }
                    "unconfirmed" => r
                        .profile_id
                        .clone()
                        .map(|bap_id| Attribution::Unconfirmed { bap_id }),
                    _ => None,
                };
                if let Some(issuer) = collectables::issuer_view(&view) {
                    resolved.entry(issuer.key).or_insert(r);
                }
            }
            view
        })
        .collect();
    let mut bnt_views: BTreeMap<&str, BntAssetView> = BTreeMap::new();
    let compact_bnt: Vec<CompactAsset> = bnt_indices
        .iter()
        .map(|&idx| {
            let asset = &snap.bnt_assets[idx];
            bnt_views.insert(asset.asset_id.as_str(), bnt_asset_view_from_snapshot(asset));
            let first_issuer = asset
                .issuers
                .first()
                .and_then(|k| collectables::normalize_issuer(k));
            let attribution = first_issuer.as_deref().and_then(|key| {
                let r = issuer_ctx.resolve(key, None, true);
                let attr = match r.state {
                    "listed" | "verified" | "imitation" | "shared-name" => {
                        Some(Attribution::Verified {
                            identity_key: r.identity_key.clone(),
                            profile_id: r
                                .profile_id
                                .clone()
                                .unwrap_or_else(|| r.identity_key.clone()),
                            bap_id: None,
                            label: r.label.clone(),
                            image_url: r.image_url.clone(),
                            listed: r.state == "listed",
                        })
                    }
                    "unconfirmed" => r
                        .profile_id
                        .clone()
                        .map(|bap_id| Attribution::Unconfirmed { bap_id }),
                    _ => None,
                };
                let probe = Item {
                    issuer: key.to_string(),
                    issuer_attested: true,
                    attribution: attr.clone(),
                    ..Item::default()
                };
                if let Some(issuer) = collectables::issuer_view(&probe) {
                    resolved.entry(issuer.key).or_insert(r);
                }
                attr
            });
            CompactAsset {
                asset_id: asset.asset_id.clone(),
                deploy: asset.deploy.clone(),
                kind: asset.kind.clone(),
                sym: asset.sym.clone().unwrap_or_default(),
                name: asset.name.clone().unwrap_or_default(),
                image_url: asset.image_url.clone().unwrap_or_default(),
                issuers: asset.issuers.clone(),
                attribution,
            }
        })
        .collect();
    let model = collectables::group(&projected, &compact_bnt);
    let by_outpoint: BTreeMap<_, _> = indices
        .iter()
        .map(|&idx| (snap.items[idx].outpoint.as_str(), idx))
        .collect();
    let shelves = model
        .issuers
        .into_iter()
        .map(|s| {
            let issuer = s.issuer;
            let r = resolved.get(&issuer.key);
            let shelf_items: Vec<String> = s
                .items
                .iter()
                .filter(|op| by_outpoint.contains_key(op.as_str()))
                .cloned()
                .collect();
            let mut bnt_tokens = Vec::new();
            let mut bnt_items = Vec::new();
            for aid in &s.bnt {
                if let Some(view) = bnt_views.get(aid.as_str()) {
                    if view.kind == "item" {
                        bnt_items.push(view.clone());
                    } else {
                        bnt_tokens.push(view.clone());
                    }
                }
            }
            let proven_count = shelf_items
                .iter()
                .filter(|op| {
                    by_outpoint
                        .get(op.as_str())
                        .is_some_and(|&idx| authenticity_display(&snap.items[idx].authenticity_status).1 == "brc150")
                })
                .count();
            let quantity_label = handcash_engine::collectables::quantity_label(
                shelf_items.len(),
                proven_count,
                bnt_tokens.len(),
                bnt_items.len(),
            );
            IdentityShelf {
                collections: s
                    .collections
                    .iter()
                    .map(|c| {
                        (
                            c.key.clone(),
                            c.label.clone(),
                            c.items
                                .iter()
                                .filter(|op| by_outpoint.contains_key(op.as_str()))
                                .cloned()
                                .collect(),
                        )
                    })
                    .collect(),
                loose: s
                    .loose
                    .iter()
                    .filter(|op| by_outpoint.contains_key(op.as_str()))
                    .cloned()
                    .collect(),
                bnt_tokens,
                bnt_items,
                faces: FacepileList(Arc::new(
                    s.faces
                        .iter()
                        .take(FACE_LIMIT)
                        .map(|f| {
                            let art = snap
                                .item_art
                                .get(&f.outpoint)
                                .map(|u| SharedArtworkSrc::new(Arc::clone(u)))
                                .or_else(|| {
                                    let raw = f.image_url.trim();
                                    if !raw.is_empty() && !raw.starts_with("art:") {
                                        Some(SharedArtworkSrc::new(raw))
                                    } else {
                                        None
                                    }
                                });
                            (f.outpoint.clone(), art)
                        })
                        .collect(),
                )),
                fingerprint_id: issuer
                    .profile_id
                    .clone()
                    .or(issuer.identity_key.clone())
                    .or_else(|| {
                        issuer
                            .key
                            .strip_prefix("issuer:signer:")
                            .map(ToString::to_string)
                    }),
                avatar_url: issuer.image_url.map(SharedArtworkSrc::new),
                label: issuer.label.clone(),
                trust_state: r.map(|r| r.state).unwrap_or("claim"),
                title: issuer.label,
                items: Arc::new(shelf_items),
                quantity_label,
                key: issuer.key,
            }
        })
        .collect();
    let loose = model
        .ungrouped
        .iter()
        .filter(|op| by_outpoint.contains_key(op.as_str()))
        .cloned()
        .collect();
    let ungrouped_bnt: Vec<BntAssetView> = model
        .ungrouped_bnt
        .iter()
        .filter_map(|aid| bnt_views.get(aid.as_str()).cloned())
        .collect();
    (shelves, loose, ungrouped_bnt)
}

pub(crate) use crate::ui_helpers::{
    is_item_pending_scan, is_item_ready_for_display, pending_scan_count_for_snapshot,
};

fn compute_grouped_inventory(
    snap: &WalletSnapshot,
    services: &AppServices,
    chain: &str,
    q: &str,
) -> Arc<GroupedInventory> {
    let searching = !q.trim().is_empty();
    let pending_scan_count = pending_scan_count_for_snapshot(snap);
    let filtered: Vec<usize> = if searching {
        snap.items
            .iter()
            .enumerate()
            .filter(|(_, item)| item_matches(item, snap, q))
            .map(|(idx, _)| idx)
            .collect()
    } else {
        snap.items
            .iter()
            .enumerate()
            .filter(|(_, item)| is_item_ready_for_display(item, snap))
            .map(|(idx, _)| idx)
            .collect()
    };
    let filtered_bnt: Vec<usize> = if searching {
        snap.bnt_assets
            .iter()
            .enumerate()
            .filter(|(_, asset)| bnt_asset_matches(asset, q))
            .map(|(idx, _)| idx)
            .collect()
    } else {
        (0..snap.bnt_assets.len()).collect()
    };
    let filtered_empty = filtered.is_empty() && filtered_bnt.is_empty();
    let visible_outpoints: Vec<String> = filtered
        .iter()
        .filter_map(|&idx| snap.items.get(idx).map(|i| i.outpoint.clone()))
        .collect();
    let (shelves, ungrouped, ungrouped_bnt) =
        group_by_identity(&filtered, &filtered_bnt, snap, services, chain);
    Arc::new(GroupedInventory {
        filtered_empty,
        pending_scan_count,
        visible_outpoints,
        shelves,
        ungrouped,
        ungrouped_bnt,
    })
}

fn set_bnt_selected(
    mut selected_bnt: Signal<BTreeSet<String>>,
    selected_outpoints: Signal<BTreeSet<String>>,
    dock_spec: Option<Signal<Option<DockSpec>>>,
    asset_id: &str,
    on: bool,
) {
    let mut next = selected_bnt.read().clone();
    if on {
        next.insert(asset_id.to_string());
    } else {
        next.remove(asset_id);
    }
    let total = next.len() + selected_outpoints.peek().len();
    selected_bnt.set(next);
    if let Some(mut dock) = dock_spec {
        let desired = selection_dock_spec(total);
        if *dock.peek() != desired {
            dock.set(desired);
        }
    }
}

fn bnt_item_grid_card(
    asset: &BntAssetView,
    is_selected: bool,
    mut nav_child: Signal<Option<NavChild>>,
    selected_bnt: Signal<BTreeSet<String>>,
    selected_outpoints: Signal<BTreeSet<String>>,
    dock_spec: Option<Signal<Option<DockSpec>>>,
) -> Element {
    let aid = asset.asset_id.clone();
    let aid_send = asset.asset_id.clone();
    let aid_sel = asset.asset_id.clone();
    let lbl = asset.display_label();
    let sub = asset.amount_display.clone();
    rsx! {
        li {
            key: "bnt:{asset.asset_id}",
            class: if is_selected {
                "collection-grid-card collectable-card is-selected"
            } else {
                "collection-grid-card collectable-card"
            },
            "data-aeon-part": "bnt-item-card",
            "data-selected": if is_selected { Some("true") } else { None },
            button {
                r#type: "button",
                class: "collection-grid-main collectable-main",
                onclick: move |_| { crate::sound::click();
                    nav_child.set(Some(NavChild::BntAssetDetails(aid.clone())));
                },
                div { class: "collectable-media",
                    if let Some(ref art_url) = asset.image_url {
                        ArtworkImage { class: "collectable-img", src: art_url.clone(), alt: lbl.clone(), width: 160, height: 160 }
                    } else {
                        span { class: "collectable-media-fallback", "aria-hidden": "true",
                            CollectablesIcon { size: 36 }
                        }
                    }
                    span {
                        class: "collectable-verify-mark collectable-verify-mark--done",
                        aria_label: "Verified BNT",
                        title: "Verified · BNT",
                        CheckIcon { size: 10 }
                    }
                }
                MiddleEllipsisName { class: "collection-grid-name", label: lbl.clone() }
                span { class: "collection-grid-host", "{sub}" }
            }
            div { class: "collectable-card-actions",
                CollectSelect {
                    class: "collect-select--inline",
                    checked: is_selected,
                    disabled: false,
                    label: if is_selected { format!("Deselect {lbl}") } else { format!("Select {lbl}") },
                    on_change: move |on: bool| set_bnt_selected(selected_bnt, selected_outpoints, dock_spec, &aid_sel, on),
                }
                button {
                    r#type: "button",
                    class: "collectable-send-btn",
                    title: "Send {lbl}",
                    aria_label: "Send {lbl}",
                    onclick: move |_| { crate::sound::click();
                        nav_child.set(Some(NavChild::BntAssetDetails(aid_send.clone())));
                    },
                    SendIcon { size: 14 }
                }
            }
        }
    }
}

fn bnt_item_list_row(
    asset: &BntAssetView,
    is_selected: bool,
    mut nav_child: Signal<Option<NavChild>>,
    selected_bnt: Signal<BTreeSet<String>>,
    selected_outpoints: Signal<BTreeSet<String>>,
    dock_spec: Option<Signal<Option<DockSpec>>>,
) -> Element {
    let aid = asset.asset_id.clone();
    let aid_send = asset.asset_id.clone();
    let aid_sel = asset.asset_id.clone();
    let lbl = asset.display_label();
    let sub = asset.amount_display.clone();
    rsx! {
        li {
            key: "bnt:{asset.asset_id}",
            class: if is_selected {
                "connected-app-row collectable-row is-selected"
            } else {
                "connected-app-row collectable-row"
            },
            "data-aeon-part": "bnt-item-row",
            "data-selected": if is_selected { Some("true") } else { None },
            button {
                r#type: "button",
                class: "connected-app-main collectable-row-main",
                onclick: move |_| { crate::sound::click();
                    nav_child.set(Some(NavChild::BntAssetDetails(aid.clone())));
                },
                div { class: "collectable-media collectable-media-sm",
                    if let Some(ref art_url) = asset.image_url {
                        ArtworkImage { class: "collectable-img", src: art_url.clone(), alt: lbl.clone(), width: 44, height: 44 }
                    } else {
                        span { class: "collectable-media-fallback", "aria-hidden": "true",
                            CollectablesIcon { size: 22 }
                        }
                    }
                    span {
                        class: "collectable-verify-mark collectable-verify-mark--done",
                        aria_label: "Verified BNT",
                        title: "Verified · BNT",
                        CheckIcon { size: 10 }
                    }
                }
                div { class: "connected-app-body",
                    MiddleEllipsisName { class: "connected-app-name", label: lbl.clone() }
                    span { class: "connected-app-host", "{sub}" }
                }
            }
            div { class: "collectable-row-actions",
                button {
                    r#type: "button",
                    class: "collectable-send-btn collectable-send-btn--row",
                    title: "Send {lbl}",
                    aria_label: "Send {lbl}",
                    onclick: move |_| { crate::sound::click();
                        nav_child.set(Some(NavChild::BntAssetDetails(aid_send.clone())));
                    },
                    SendIcon { size: 14 }
                }
                CollectSelect {
                    class: "collect-select--row",
                    checked: is_selected,
                    disabled: false,
                    label: if is_selected { format!("Deselect {lbl}") } else { format!("Select {lbl}") },
                    on_change: move |on: bool| set_bnt_selected(selected_bnt, selected_outpoints, dock_spec, &aid_sel, on),
                }
            }
        }
    }
}

fn bnt_items_list(
    assets: &[BntAssetView],
    grid: bool,
    selected_bnt_set: &BTreeSet<String>,
    nav_child: Signal<Option<NavChild>>,
    selected_bnt: Signal<BTreeSet<String>>,
    selected_outpoints: Signal<BTreeSet<String>>,
    dock_spec: Option<Signal<Option<DockSpec>>>,
) -> Element {
    if grid {
        rsx! {
            ul { class: "collection-grid collectables-grid",
                for asset in assets.iter() {
                    {bnt_item_grid_card(
                        asset,
                        selected_bnt_set.contains(&asset.asset_id),
                        nav_child,
                        selected_bnt,
                        selected_outpoints,
                        dock_spec,
                    )}
                }
            }
        }
    } else {
        rsx! {
            ul { class: "connected-app-list collectables-list",
                for asset in assets.iter() {
                    {bnt_item_list_row(
                        asset,
                        selected_bnt_set.contains(&asset.asset_id),
                        nav_child,
                        selected_bnt,
                        selected_outpoints,
                        dock_spec,
                    )}
                }
            }
        }
    }
}

fn collect_grid_card(
    item: &ItemCardRow,
    art_url: Option<String>,
    is_selected: bool,
    mut nav_child: Signal<Option<NavChild>>,
    selected_outpoints: Signal<BTreeSet<String>>,
    dock_spec: Option<Signal<Option<DockSpec>>>,
) -> Element {
    let outpoint = item.outpoint.clone();
    let outpoint_send = item.outpoint.clone();
    let outpoint_select = item.outpoint.clone();
    rsx! {
        li {
            key: "{item.outpoint}",
            class: if is_selected {
                "collection-grid-card collectable-card is-selected"
            } else {
                "collection-grid-card collectable-card"
            },
            "data-selected": if is_selected { Some("true") } else { None },
            button {
                r#type: "button",
                class: "collection-grid-main collectable-main",
                onclick: move |_| { crate::sound::click();
                    nav_child.set(Some(NavChild::CollectableDetails(outpoint.clone())));
                },
                div { class: "collectable-media",
                    if let Some(ref art_url) = art_url.filter(|u| !is_glb_model_item(&item.mime, Some(u.as_str()))) {
                        ArtworkImage { class: "collectable-img", src: art_url.clone(), alt: item.name.clone(), width: 160, height: 160 }
                    } else {
                        span { class: "collectable-media-fallback", "aria-hidden": "true",
                            CollectablesIcon { size: 36 }
                        }
                    }
                    CollectableVerifyMark {
                        authenticity_status: item.authenticity_status.clone(),
                    }
                }
                MiddleEllipsisName { class: "collection-grid-name", label: item.name.clone() }
                span { class: "collection-grid-host", "aria-hidden": "true", "\u{a0}" }
            }
            div { class: "collectable-card-actions",
                CollectSelect {
                    class: "collect-select--inline",
                    checked: is_selected,
                    disabled: false,
                    label: if is_selected { format!("Deselect {}", item.name) } else { format!("Select {}", item.name) },
                    on_change: move |on: bool| set_outpoint_selected(selected_outpoints, dock_spec, &outpoint_select, on),
                }
                button {
                    r#type: "button",
                    class: "collectable-send-btn",
                    title: "Send {item.name}",
                    aria_label: "Send {item.name}",
                    onclick: move |_| { crate::sound::click();
                        nav_child.set(Some(NavChild::SendCollectable(outpoint_send.clone())));
                    },
                    SendIcon { size: 14 }
                }
            }
        }
    }
}

fn collect_list_row(
    item: &ItemCardRow,
    art_url: Option<String>,
    is_selected: bool,
    mut nav_child: Signal<Option<NavChild>>,
    selected_outpoints: Signal<BTreeSet<String>>,
    dock_spec: Option<Signal<Option<DockSpec>>>,
) -> Element {
    let outpoint = item.outpoint.clone();
    let outpoint_send = item.outpoint.clone();
    let outpoint_select = item.outpoint.clone();
    rsx! {
        li {
            key: "{item.outpoint}",
            class: if is_selected {
                "connected-app-row collectable-row is-selected"
            } else {
                "connected-app-row collectable-row"
            },
            "data-selected": if is_selected { Some("true") } else { None },
            button {
                r#type: "button",
                class: "connected-app-main collectable-row-main",
                onclick: move |_| { crate::sound::click();
                    nav_child.set(Some(NavChild::CollectableDetails(outpoint.clone())));
                },
                div { class: "collectable-media collectable-media-sm",
                    if let Some(art_url) = art_url {
                        ArtworkImage { class: "collectable-img", src: art_url.clone(), alt: item.name.clone(), width: 44, height: 44 }
                    } else {
                        span { class: "collectable-media-fallback", "aria-hidden": "true",
                            CollectablesIcon { size: 22 }
                        }
                    }
                    CollectableVerifyMark {
                        authenticity_status: item.authenticity_status.clone(),
                    }
                }
                div { class: "connected-app-body",
                    MiddleEllipsisName { class: "connected-app-name", label: item.name.clone() }
                    span { class: "connected-app-host", "aria-hidden": "true", "\u{a0}" }
                }
            }
            div { class: "collectable-row-actions",
                button {
                    r#type: "button",
                    class: "collectable-send-btn collectable-send-btn--row",
                    title: "Send {item.name}",
                    aria_label: "Send {item.name}",
                    onclick: move |_| { crate::sound::click();
                        nav_child.set(Some(NavChild::SendCollectable(outpoint_send.clone())));
                    },
                    SendIcon { size: 14 }
                }
                CollectSelect {
                    class: "collect-select--row",
                    checked: is_selected,
                    disabled: false,
                    label: if is_selected { format!("Deselect {}", item.name) } else { format!("Select {}", item.name) },
                    on_change: move |on: bool| set_outpoint_selected(selected_outpoints, dock_spec, &outpoint_select, on),
                }
            }
        }
    }
}

const ITEMS_PAGE_SIZE: usize = 24;
const INITIAL_SHELVES_BATCH: usize = 12;
const SHELVES_PAGE_SIZE: usize = 30;
/// Inventories above this size group off the UI thread when not yet cached.
const SYNC_GROUP_THRESHOLD: usize = 48;

fn section_visible_count(limits: &BTreeMap<String, usize>, section_key: &str, total: usize) -> usize {
    limits
        .get(section_key)
        .copied()
        .unwrap_or(ITEMS_PAGE_SIZE)
        .min(total)
}

/// The grid or list of items inside one shelf section (or the "No issuer" section).
#[allow(clippy::too_many_arguments)]
fn collect_items_list(
    section_key: &str,
    item_outpoints: &[String],
    snap: &WalletSnapshot,
    grid: bool,
    selected_set: &BTreeSet<String>,
    nav_child: Signal<Option<NavChild>>,
    selected_outpoints: Signal<BTreeSet<String>>,
    dock_spec: Option<Signal<Option<DockSpec>>>,
    mut shelf_view: Signal<(Option<String>, BTreeMap<String, usize>)>,
) -> Element {
    // Resolve grouped outpoints against the current snapshot by stable ID (`HC-S42-01`).
    let by_outpoint: std::collections::HashMap<&str, &handcash_storage::ItemCardRow> = snap
        .items
        .iter()
        .map(|it| (it.outpoint.as_str(), it))
        .collect();
    let resolved: Vec<&handcash_storage::ItemCardRow> = item_outpoints
        .iter()
        .filter_map(|op| by_outpoint.get(op.as_str()).copied())
        .collect();
    let shown = section_visible_count(&shelf_view.read().1, section_key, resolved.len());
    let remaining = resolved.len().saturating_sub(shown);
    let next_limit = shown.saturating_add(ITEMS_PAGE_SIZE);
    let more_key = section_key.to_string();
    let list_el = if grid {
        rsx! {
            ul { class: "collection-grid collectables-grid",
                for item in resolved.iter().take(shown).copied() {
                    { collect_grid_card(
                        item,
                        snap.item_art.get(&item.outpoint).map(|u| u.to_string()),
                        selected_set.contains(&item.outpoint),
                        nav_child,
                        selected_outpoints,
                        dock_spec,
                    ) }
                }
            }
        }
    } else {
        rsx! {
            ul { class: "connected-app-list collectables-list",
                for item in resolved.iter().take(shown).copied() {
                    { collect_list_row(
                        item,
                        snap.item_art.get(&item.outpoint).map(|u| u.to_string()),
                        selected_set.contains(&item.outpoint),
                        nav_child,
                        selected_outpoints,
                        dock_spec,
                    ) }
                }
            }
        }
    };
    rsx! {
        {list_el}
        if remaining > 0 {
            div { class: "collect-load-more",
                button {
                    r#type: "button",
                    class: "btn btn-ghost collect-load-more-btn",
                    onclick: move |_| { crate::sound::click();
                        let mut next = shelf_view.peek().clone();
                        next.1.insert(more_key.clone(), next_limit);
                        shelf_view.set(next);
                    },
                    "Show more ({remaining} remaining)"
                }
            }
        }
    }
}

fn item_matches(item: &ItemCardRow, snap: &WalletSnapshot, query: &str) -> bool {
    handcash_engine::collectables::matches(&read_item(item, snap), query)
}

pub(crate) fn search_suggestions(
    snap: &WalletSnapshot,
    query: &str,
) -> Vec<crate::ui::primitives::SearchSuggestion> {
    let q = query.trim();
    if q.is_empty() || snap.items.is_empty() {
        return Vec::new();
    }
    let (terms, draft) = crate::ui::primitives::split_panel_query(q);
    if draft.is_empty() {
        return Vec::new();
    }
    let held: Vec<_> = snap.items.iter().map(|i| read_item(i, snap)).collect();
    handcash_engine::collectables::suggestions(&draft, &terms, &held, 6)
        .into_iter()
        .map(|s| crate::ui::primitives::SearchSuggestion {
            term: s.term,
            label: s.label,
            kind: s.kind.to_string(),
            count: s.count,
        })
        .collect()
}

/// 1:1 port of `src/components/InventoryPanel.tsx`: issuer shelves (accordion, one open),
/// nested collections, "No issuer" section, group select and the selection dock.
#[component]
pub fn InventoryPanel(
    #[props(default = "main".to_string())] chain: String,
    snap: WalletSnapshot,
    view: Signal<CollectionView>,
    mut nav_child: Signal<Option<NavChild>>,
    #[props(default)] query_ext: Option<Signal<String>>,
    #[props(default)] selected_outpoints_ext: Option<Signal<BTreeSet<String>>>,
    #[props(default)] selected_bnt_ext: Option<Signal<BTreeSet<String>>>,
    #[props(default)] dock_spec: Option<Signal<Option<DockSpec>>>,
    #[props(default)] dock_trigger: Option<Signal<DockTrigger>>,
    #[props(default = true)] is_visible: bool,
) -> Element {
    let services = use_context::<Arc<AppServices>>();
    let local_query = use_signal(String::new);
    let mut query = query_ext.unwrap_or(local_query);
    let local_selected = use_signal(BTreeSet::<String>::new);
    let mut selected_outpoints = selected_outpoints_ext.unwrap_or(local_selected);
    let local_selected_bnt = use_signal(BTreeSet::<String>::new);
    let mut selected_bnt = selected_bnt_ext.unwrap_or(local_selected_bnt);
    let mut shelf_view = use_signal(|| (Option::<String>::None, BTreeMap::<String, usize>::new()));
    let prev_shelf_counts =
        use_hook(|| std::rc::Rc::new(std::cell::RefCell::new(Option::<BTreeMap<String, usize>>::None)));
    let lit_seq = use_hook(|| std::rc::Rc::new(std::cell::Cell::new(0u64)));
    let mut lit_shelves = use_signal(BTreeMap::<String, (u64, usize)>::new);
    let last_prefetch_key =
        use_hook(|| std::rc::Rc::new(std::cell::RefCell::new((String::new(), 0usize))));
    type GroupCacheKey = (usize, u64, usize, usize, usize, String, String);
    let last_grouped =
        use_hook(|| std::rc::Rc::new(std::cell::RefCell::new(Option::<Arc<GroupedInventory>>::None)));
    let last_grouped_gen = use_hook(|| std::rc::Rc::new(std::cell::Cell::new(0u64)));
    let last_seq = use_hook(|| {
        std::rc::Rc::new(std::cell::Cell::new(
            dock_trigger.map(|t| t.peek().seq).unwrap_or_default(),
        ))
    });
    let selected_bnt_ordered_ref =
        use_hook(|| std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new())));
    let is_visible_ref = use_hook(|| std::rc::Rc::new(std::cell::Cell::new(is_visible)));
    is_visible_ref.set(is_visible);

    // Trigger bounded background prefetch only when the item list changes, never on
    // every thumbnail arrival, keystroke, shelf toggle, or checkbox click.
    let prefetch_key = (chain.clone(), snap.items.len());
    if !snap.items.is_empty() && *last_prefetch_key.borrow() != prefetch_key {
        *last_prefetch_key.borrow_mut() = prefetch_key;
        services.prefetch_missing_item_art(&chain, &snap);
        services.backfill_missing_inscription_metadata(&chain, &snap);
        services.maybe_sync_missing_identities_from_peers(&chain, &snap);
    }

    let selected_ordered_ref =
        use_hook(|| std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new())));
    let q = query.read().clone();
    let searching = !q.trim().is_empty();
    let suggestions = search_suggestions(&snap, &q);
    let cur_view = *view.read();
    let grid = cur_view == CollectionView::Grid;
    let open_key = shelf_view.read().0.clone();

    let has_any_assets = !snap.items.is_empty() || !snap.bnt_assets.is_empty();
    let cache_key: GroupCacheKey = (
        Arc::as_ptr(&snap.items) as usize,
        snap.items_total,
        Arc::as_ptr(&snap.item_meta) as usize,
        Arc::as_ptr(&snap.item_art) as usize,
        Arc::as_ptr(&snap.bnt_assets) as usize,
        chain.clone(),
        q.clone(),
    );
    let sync_grouped: Option<Arc<GroupedInventory>> = if !has_any_assets {
        None
    } else if let Some(hit) = lookup_global_group_cache(&snap, &chain, &q) {
        Some(hit)
    } else if snap.items.len() <= SYNC_GROUP_THRESHOLD {
        let grouped = compute_grouped_inventory(&snap, &services, &chain, &q);
        store_global_group_cache(&snap, chain.clone(), q.clone(), Arc::clone(&grouped));
        Some(grouped)
    } else {
        None
    };

    let needs_bg_group = has_any_assets && sync_grouped.is_none();
    let bg_snap = snap.clone();
    let bg_services = Arc::clone(&services);
    let bg_chain = chain.clone();
    let bg_q = q.clone();
    let group_job = use_resource(use_reactive((&cache_key, &needs_bg_group), move |(key, needed)| {
        let snap_for_bg = bg_snap.clone();
        let svc_for_bg = Arc::clone(&bg_services);
        let chain_for_bg = bg_chain.clone();
        let q_for_bg = bg_q.clone();
        async move {
            if !needed {
                return None;
            }
            let snap_cache = snap_for_bg.clone();
            let chain_cache = chain_for_bg.clone();
            let q_cache = q_for_bg.clone();
            let rt = svc_for_bg.engine.runtime_handle().clone();
            let handle = rt.spawn_blocking(move || {
                compute_grouped_inventory(&snap_for_bg, &svc_for_bg, &chain_for_bg, &q_for_bg)
            });
            if let Ok(grouped) = handle.await {
                store_global_group_cache(&snap_cache, chain_cache, q_cache, Arc::clone(&grouped));
                Some((key, grouped))
            } else {
                None
            }
        }
    }));

    let resolved_grouped: Option<Arc<GroupedInventory>> = sync_grouped.or_else(|| {
        group_job
            .read()
            .as_ref()
            .and_then(|opt| opt.as_ref())
            .filter(|(k, _)| *k == cache_key)
            .map(|(_, g)| Arc::clone(g))
    });

    if !has_any_assets || last_grouped_gen.get() != snap.engine_generation {
        *last_grouped.borrow_mut() = None;
        last_grouped_gen.set(snap.engine_generation);
    }
    if let Some(ref g) = resolved_grouped {
        *last_grouped.borrow_mut() = Some(Arc::clone(g));
    }
    let active_grouped: Option<Arc<GroupedInventory>> =
        resolved_grouped.clone().or_else(|| last_grouped.borrow().clone());

    // Reconcile selection against currently visible items (matching TS `reconcileCollectableSelection`
    // on search-filtered `availableItems`), dropping hidden or removed outpoints.
    {
        let current_selected = selected_outpoints.peek();
        if !current_selected.is_empty() {
            let visible_outpoints: Option<std::collections::HashSet<&str>> = if !searching {
                Some(snap.items.iter().map(|i| i.outpoint.as_str()).collect())
            } else {
                resolved_grouped.as_ref().map(|g| {
                    let live: std::collections::HashSet<&str> =
                        snap.items.iter().map(|i| i.outpoint.as_str()).collect();
                    g.visible_outpoints
                        .iter()
                        .filter(|op| live.contains(op.as_str()))
                        .map(String::as_str)
                        .collect()
                })
            };
            if let Some(visible) = visible_outpoints {
                let kept: BTreeSet<String> = current_selected
                    .iter()
                    .filter(|op| visible.contains(op.as_str()))
                    .cloned()
                    .collect();
                let changed = *current_selected != kept;
                let prev_len = current_selected.len();
                let kept_len = kept.len();
                drop(current_selected);
                if changed {
                    trace_collect_select(&format!("reconcile dropped={} kept={} searching={searching}", prev_len.saturating_sub(kept_len), kept_len));
                    selected_outpoints.set(kept);
                }
            }
        }
    }

    let selected_set = selected_outpoints.read().clone();
    let selected_ordered: Vec<String> = if selected_set.is_empty() {
        Vec::new()
    } else if searching {
        if let Some(ref g) = resolved_grouped {
            let live: std::collections::HashSet<&str> =
                snap.items.iter().map(|i| i.outpoint.as_str()).collect();
            g.visible_outpoints
                .iter()
                .filter(|op| live.contains(op.as_str()) && selected_set.contains(op.as_str()))
                .cloned()
                .collect()
        } else {
            snap.items
                .iter()
                .filter(|item| selected_set.contains(&item.outpoint))
                .map(|item| item.outpoint.clone())
                .collect()
        }
    } else {
        snap.items
            .iter()
            .filter(|item| selected_set.contains(&item.outpoint))
            .map(|item| item.outpoint.clone())
            .collect()
    };
    *selected_ordered_ref.borrow_mut() = selected_ordered.clone();

    let selected_bnt_set = {
        let cur = selected_bnt.peek();
        if !cur.is_empty() {
            let held: std::collections::HashSet<&str> = snap
                .bnt_assets
                .iter()
                .map(|a| a.asset_id.as_str())
                .collect();
            let kept: BTreeSet<String> = cur
                .iter()
                .filter(|id| held.contains(id.as_str()))
                .cloned()
                .collect();
            let changed = *cur != kept;
            drop(cur);
            if changed {
                selected_bnt.set(kept);
            }
        } else {
            drop(cur);
        }
        selected_bnt.read().clone()
    };
    let selected_bnt_ordered: Vec<String> = if selected_bnt_set.is_empty() {
        Vec::new()
    } else {
        snap.bnt_assets
            .iter()
            .filter(|a| selected_bnt_set.contains(&a.asset_id))
            .map(|a| a.asset_id.clone())
            .collect()
    };
    *selected_bnt_ordered_ref.borrow_mut() = selected_bnt_ordered.clone();

    let total_selected = selected_ordered.len() + selected_bnt_ordered.len();

    // Selection dock: Cancel (danger) · Burn (N) · Send (N), matching TS `InventoryPanel.tsx`.
    // Only push dock updates while visible so a keep-alive mounted panel never overwrites another tab's dock.
    if is_visible {
        if let Some(mut dock) = dock_spec {
            let desired = selection_dock_spec(total_selected);
            if *dock.peek() != desired {
                dock.set(desired);
            }
        }
    }
    use_effect(move || {
        let Some(trigger) = dock_trigger else {
            return;
        };
        let trig = *trigger.read();
        if trig.seq == last_seq.get() {
            return;
        }
        last_seq.set(trig.seq);
        if !is_visible_ref.get() {
            return;
        }
        let all: Vec<String> = selected_ordered_ref.borrow().clone();
        let all_bnt: Vec<String> = selected_bnt_ordered_ref.borrow().clone();
        match trig.action_id {
            "cancel-selection" => {
                selected_outpoints.set(BTreeSet::new());
                selected_bnt.set(BTreeSet::new());
                if let Some(mut dock) = dock_spec {
                    dock.set(None);
                }
            }
            "burn-selected" => {
                if !all.is_empty() {
                    nav_child.set(Some(NavChild::BurnCollectables(all)));
                } else if let Some(first_bnt) = all_bnt.first() {
                    nav_child.set(Some(NavChild::BurnBnt(first_bnt.clone())));
                }
            }
            "send-selected" => {
                if !all.is_empty() {
                    nav_child.set(Some(NavChild::SendCollectables(all)));
                } else if let Some(first_bnt) = all_bnt.first() {
                    nav_child.set(Some(NavChild::SendBnt(first_bnt.clone())));
                }
            }
            _ => {}
        }
    });

    // Progressive first-frame reveal: mount the first 12 shelves immediately (filling the
    // viewport with <= 48 facepile icons instead of 120), then expand to 30 on the next tick.
    let shelves_hydrated = shelf_view.read().1.contains_key("__shelves__");
    let needs_shelf_hydrate = active_grouped
        .as_ref()
        .is_some_and(|g| g.shelves.len() > INITIAL_SHELVES_BATCH)
        && !shelves_hydrated;
    let svc_hydrate = Arc::clone(&services);
    use_effect(move || {
        if !needs_shelf_hydrate || shelf_view.peek().1.contains_key("__shelves__") {
            return;
        }
        let handle = svc_hydrate.engine.runtime_handle().clone();
        spawn(async move {
            let _ = handle
                .spawn(async { tokio::time::sleep(std::time::Duration::from_millis(16)).await })
                .await;
            if !shelf_view.peek().1.contains_key("__shelves__") {
                let mut next = shelf_view.peek().clone();
                next.1.insert("__shelves__".to_string(), SHELVES_PAGE_SIZE);
                shelf_view.set(next);
            }
        });
    });

    // Light up any shelf whose item count grows as background scans populate it.
    if let Some(ref grouped) = active_grouped {
        let current_counts: BTreeMap<String, usize> = grouped
            .shelves
            .iter()
            .map(|s| (s.key.clone(), s.items.len()))
            .collect();
        let mut grown: Vec<(String, usize)> = Vec::new();
        {
            let mut prev_guard = prev_shelf_counts.borrow_mut();
            if let Some(ref prev) = *prev_guard {
                for (k, &cnt) in &current_counts {
                    let before = prev.get(k).copied().unwrap_or(0);
                    if cnt > before {
                        grown.push((k.clone(), cnt - before));
                    }
                }
            }
            *prev_guard = Some(current_counts);
        }
        if !grown.is_empty() {
            let next_seq = lit_seq.get().wrapping_add(1);
            lit_seq.set(next_seq);
            {
                let mut next_lit = lit_shelves.peek().clone();
                for (k, delta) in &grown {
                    let prev_delta = next_lit.get(k).map(|(_, d)| *d).unwrap_or(0);
                    next_lit.insert(k.clone(), (next_seq, prev_delta + *delta));
                }
                lit_shelves.set(next_lit);
            }
            let keys_to_clear: Vec<String> = grown.into_iter().map(|(k, _)| k).collect();
            let clear_handle = services.engine.runtime_handle().clone();
            spawn(async move {
                let _ = clear_handle
                    .spawn(async { tokio::time::sleep(std::time::Duration::from_millis(2400)).await })
                    .await;
                let mut cur = lit_shelves.peek().clone();
                let mut changed = false;
                for k in keys_to_clear {
                    if cur.get(&k).is_some_and(|(s, _)| *s == next_seq) {
                        cur.remove(&k);
                        changed = true;
                    }
                }
                if changed {
                    lit_shelves.set(cur);
                }
            });
        }
    }

    let pending_scan_count: u64 = active_grouped
        .as_ref()
        .map_or_else(|| pending_scan_count_for_snapshot(&snap), |g| g.pending_scan_count);
    let lit_snapshot = lit_shelves.read().clone();

    let shelves_len = active_grouped.as_ref().map_or(0, |g| g.shelves.len());
    let shelves_shown = shelf_view
        .read()
        .1
        .get("__shelves__")
        .copied()
        .unwrap_or(INITIAL_SHELVES_BATCH)
        .min(shelves_len);
    let shelves_remaining = shelves_len.saturating_sub(shelves_shown);
    let next_shelves_limit = shelves_shown.max(SHELVES_PAGE_SIZE).saturating_add(SHELVES_PAGE_SIZE);

    rsx! {
        div {
            class: "nav-section-body nav-section-with-scroll",
            "data-aeon-scope": "collectables",
            "data-aeon-state": cur_view.as_str(),
            "data-view": cur_view.as_str(),

            div { class: "connected-panel-head",
                h2 { "Collect" }
                crate::ui::primitives::TitlebarActions {
                    section: crate::machines::NavSection::Collectables,
                    class: "connected-panel-head-actions",
                    if has_any_assets {
                        crate::ui::primitives::PanelFilter {
                            id: "collectables-search-input".to_string(),
                            label: "Search collectables by name, trait or id".to_string(),
                            placeholder: "Name, trait or id".to_string(),
                            value: q.clone(),
                            on_value_change: move |next| query.set(next),
                            suggestions,
                            shown: active_grouped.as_ref().map_or(snap.items.len(), |g| g.visible_outpoints.len()),
                            total: snap.items.len(),
                            menu_key: Some("collectables-search"),
                        }
                    }
                    CollectionViewToggle { view }
                }
            }

            if !has_any_assets {
                EmptyState {
                    icon: Some(rsx! { CollectablesIcon { size: 28 } }),
                    title: "No collectables here",
                    body: Some("Items and tokens sent to this wallet show up here.".into()),
                }
            } else {
                div { class: "nav-section-scroll-body",
                    if pending_scan_count > 0 {
                        div {
                            class: "collect-pending-scan-bar",
                            "data-aeon-part": "collect-pending-scan-bar",
                            "data-active": "true",
                            span { class: "collect-pending-scan-dot", "aria-hidden": "true" }
                            span { class: "collect-pending-scan-text",
                                "{group_thousands(pending_scan_count)} pending scan"
                            }
                            span { class: "collect-pending-scan-sub",
                                "Scanning proofs & artwork in background…"
                            }
                        }
                    }
                    if let Some(ref grouped) = active_grouped {
                        if grouped.filtered_empty {
                            if !searching && grouped.pending_scan_count > 0 {
                                div { class: "friends-empty",
                                    strong { "Scanning {group_thousands(grouped.pending_scan_count)} collectables…" }
                                    span { "Items appear automatically as their proofs and artwork finish scanning." }
                                }
                            } else if !searching {
                                div { class: "friends-empty",
                                    strong { "No collectables here" }
                                    span { "Items and tokens sent to this wallet show up here." }
                                }
                            } else {
                                div { class: "friends-empty",
                                    strong { "No collectables found" }
                                    span { "Try another name, trait, origin, or id." }
                                }
                            }
                        } else {
                            section { class: "collect-items-section", aria_label: "Issuers and items",
                                div { class: "collect-collections",
                                    for shelf in grouped.shelves.iter().take(shelves_shown) {
                                        {
                                            let open = open_key.as_deref() == Some(shelf.key.as_str());
                                            let shelf_bnt_ids: Vec<String> = shelf
                                                .bnt_tokens
                                                .iter()
                                                .chain(shelf.bnt_items.iter())
                                                .map(|a| a.asset_id.clone())
                                                .collect();
                                            let shelf_total_selectable = shelf.items.len() + shelf_bnt_ids.len();
                                            let shelf_selected_items = if selected_set.is_empty() {
                                                0
                                            } else {
                                                shelf
                                                    .items
                                                    .iter()
                                                    .filter(|op| selected_set.contains(op.as_str()))
                                                    .count()
                                            };
                                            let shelf_selected_bnt = if selected_bnt_set.is_empty() {
                                                0
                                            } else {
                                                shelf_bnt_ids
                                                    .iter()
                                                    .filter(|id| selected_bnt_set.contains(id.as_str()))
                                                    .count()
                                            };
                                            let shelf_selected = shelf_selected_items + shelf_selected_bnt;
                                            let all_selected = shelf_total_selectable > 0 && shelf_selected == shelf_total_selectable;
                                            let some_selected = shelf_selected > 0 && !all_selected;
                                            let shelf_item_outpoints = Arc::clone(&shelf.items);
                                            let toggle_key = shelf.key.clone();
                                            let faces = shelf.faces.clone();
                                            let collections = &shelf.collections;
                                            let uncollected = &shelf.loose;
                                            let lit_delta = lit_snapshot.get(&shelf.key).map(|(_, d)| *d);
                                            rsx! {
                                                div {
                                                    class: "collect-collection",
                                                    key: "{shelf.key}",
                                                    "data-state": if open { "open" } else { "closed" },
                                                    "data-selected": if all_selected { Some("all") } else if some_selected { Some("some") } else { None },
                                                    "data-populating": if lit_delta.is_some() { Some("true") } else { None },
                                                    div { class: "collect-collection-head",
                                                        button {
                                                            r#type: "button",
                                                            class: "collect-collection-trigger",
                                                            "aria-expanded": "{open}",
                                                            onclick: move |_| { crate::sound::click();
                                                                let mut next = shelf_view.peek().clone();
                                                                next.0 = if next.0.as_deref() == Some(toggle_key.as_str()) {
                                                                    None
                                                                } else {
                                                                    Some(toggle_key.clone())
                                                                };
                                                                shelf_view.set(next);
                                                            },
                                                            if let Some(ref src) = shelf.avatar_url {
                                                                SharedArtworkImage {
                                                                    class: "collect-issuer-icon",
                                                                    src: src.clone(),
                                                                    width: 40,
                                                                    height: 40,
                                                                }
                                                            } else {
                                                                CollectFacepile { faces }
                                                            }
                                                        span { class: "collect-collection-body",
                                                            strong {
                                                                class: "collect-collection-name",
                                                                "data-aeon-state": shelf.trust_state,
                                                                title: "{shelf.title}",
                                                                span { class: "collect-collection-name-text", "{shelf.label}" }
                                                                IssuerTrustBadge { state: shelf.trust_state }
                                                            }
                                                            span { class: "collect-collection-meta",
                                                                if let Some(ref fp_id) = shelf.fingerprint_id {
                                                                    if shelf.key.starts_with("issuer:signer:") {
                                                                        SignerFingerprint {
                                                                            address: fp_id.clone(),
                                                                            class: Some("collect-issuer-fingerprint".to_string()),
                                                                        }
                                                                    } else {
                                                                        ProfileFingerprint {
                                                                            id: fp_id.clone(),
                                                                            class: Some("collect-issuer-fingerprint".to_string()),
                                                                            show_id: matches!(shelf.trust_state, "listed" | "verified" | "imitation" | "shared-name"),
                                                                            state: Some(shelf.trust_state.to_string()),
                                                                        }
                                                                    }
                                                                }
                                                                "{shelf.quantity_label}"
                                                                if let Some(delta) = lit_delta {
                                                                    span {
                                                                        class: "collect-collection-delta",
                                                                        "data-aeon-part": "collect-collection-delta",
                                                                        "+{delta}"
                                                                    }
                                                                }
                                                                if let Some((short_hint, _, _)) = issuer_caution_explanation(shelf.trust_state, &shelf.label) {
                                                                    span {
                                                                        class: "collect-issuer-caution-hint",
                                                                        "data-aeon-state": shelf.trust_state,
                                                                        " · {short_hint}"
                                                                    }
                                                                }
                                                                if shelf_selected > 0 {
                                                                    " · {shelf_selected} selected"
                                                                }
                                                            }
                                                        }
                                                        span { class: "collect-collection-indicator", "aria-hidden": "true",
                                                            ExpandMoreIcon { size: 20 }
                                                        }
                                                    }
                                                    CollectSelect {
                                                        class: "collect-select--group",
                                                        checked: all_selected,
                                                        mixed: some_selected,
                                                        disabled: shelf_total_selectable == 0,
                                                        label: if all_selected { format!("Deselect {}", shelf.label) } else { format!("Select {}", shelf.label) },
                                                        on_change: move |_on: bool| {
                                                            let mut next = selected_outpoints.peek().clone();
                                                            let mut next_bnt = selected_bnt.peek().clone();
                                                            let all_items_now = shelf_item_outpoints
                                                                .iter()
                                                                .all(|op| next.contains(op));
                                                            let all_bnt_now = shelf_bnt_ids
                                                                .iter()
                                                                .all(|id| next_bnt.contains(id));
                                                            let all_now = shelf_total_selectable > 0 && all_items_now && all_bnt_now;
                                                            if all_now {
                                                                for op in shelf_item_outpoints.iter() {
                                                                    next.remove(op);
                                                                }
                                                                for id in &shelf_bnt_ids {
                                                                    next_bnt.remove(id);
                                                                }
                                                            } else {
                                                                for op in shelf_item_outpoints.iter() {
                                                                    next.insert(op.clone());
                                                                }
                                                                for id in &shelf_bnt_ids {
                                                                    next_bnt.insert(id.clone());
                                                                }
                                                            }
                                                            let count = next.len() + next_bnt.len();
                                                            trace_collect_select(&format!("shelf.on_change all_now={all_now} count={count} has_dock={}", dock_spec.is_some()));
                                                            selected_outpoints.set(next);
                                                            selected_bnt.set(next_bnt);
                                                            if let Some(mut dock) = dock_spec {
                                                                let desired = selection_dock_spec(count);
                                                                if *dock.peek() != desired {
                                                                    dock.set(desired);
                                                                }
                                                            }
                                                        },
                                                    }
                                                }
                                                if open {
                                                    div { class: "collect-collection-body-content",
                                                        if let Some((_, heading, detail)) = issuer_caution_explanation(shelf.trust_state, &shelf.label) {
                                                            div {
                                                                class: "collect-issuer-caution",
                                                                "data-aeon-part": "issuer-caution",
                                                                "data-aeon-state": shelf.trust_state,
                                                                role: "note",
                                                                span { class: "collect-issuer-caution-icon", "aria-hidden": "true",
                                                                    WarningIcon { size: 15 }
                                                                }
                                                                div { class: "collect-issuer-caution-copy",
                                                                    strong { "{heading}" }
                                                                    p { "{detail}" }
                                                                }
                                                            }
                                                        }
                                                        if !shelf.bnt_tokens.is_empty() {
                                                            section { class: "collect-nested-collection", "data-aeon-part": "issuer-tokens",
                                                                if !shelf.items.is_empty() || !shelf.bnt_items.is_empty() {
                                                                    h4 { class: "collect-section-title collect-nested-title", "Tokens" }
                                                                }
                                                                TokenShelf {
                                                                    assets: shelf.bnt_tokens.clone(),
                                                                    view: cur_view.as_str().to_string(),
                                                                    selected_ids: Some(selected_bnt_set.clone()),
                                                                    on_toggle_select: Some(EventHandler::new(move |(aid, on): (String, bool)| {
                                                                        set_bnt_selected(selected_bnt, selected_outpoints, dock_spec, &aid, on);
                                                                    })),
                                                                    label: Some(format!("{} tokens", shelf.label)),
                                                                    on_open: move |id| nav_child.set(Some(NavChild::BntAssetDetails(id))),
                                                                }
                                                            }
                                                        }
                                                        if !shelf.bnt_items.is_empty() {
                                                            section { class: "collect-nested-collection", "data-aeon-part": "issuer-bnt-items",
                                                                h4 { class: "collect-section-title collect-nested-title",
                                                                    if !shelf.items.is_empty() || !shelf.bnt_tokens.is_empty() {
                                                                        "BNT items"
                                                                    } else {
                                                                        "Items"
                                                                    }
                                                                }
                                                                {bnt_items_list(&shelf.bnt_items, grid, &selected_bnt_set, nav_child, selected_bnt, selected_outpoints, dock_spec)}
                                                            }
                                                        }
                                                        for (cid, label, members) in collections.iter() {
                                                            section { class: "collect-nested-collection", key: "{cid}",
                                                                h4 { class: "collect-section-title collect-nested-title", "{label}" }
                                                                {collect_items_list(cid, members, &snap, grid, &selected_set, nav_child, selected_outpoints, dock_spec, shelf_view)}
                                                            }
                                                        }
                                                        if !uncollected.is_empty() {
                                                            section { class: "collect-nested-collection",
                                                                if !collections.is_empty() {
                                                                    h4 { class: "collect-section-title collect-nested-title", "Uncollected" }
                                                                }
                                                                {collect_items_list(&format!("{}|uncollected", shelf.key), uncollected, &snap, grid, &selected_set, nav_child, selected_outpoints, dock_spec, shelf_view)}
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            if shelves_remaining > 0 {
                                div { class: "collect-load-more",
                                    button {
                                        r#type: "button",
                                        class: "btn btn-ghost collect-load-more-btn",
                                        onclick: move |_| { crate::sound::click();
                                            let mut next = shelf_view.peek().clone();
                                            next.1.insert("__shelves__".to_string(), next_shelves_limit);
                                            shelf_view.set(next);
                                        },
                                        "Show more issuers ({shelves_remaining} remaining)"
                                    }
                                }
                            }
                            if !grouped.ungrouped.is_empty() {
                                if !grouped.shelves.is_empty() {
                                    h3 { class: "collect-section-title", "No issuer" }
                                }
                                {collect_items_list("ungrouped", &grouped.ungrouped, &snap, grid, &selected_set, nav_child, selected_outpoints, dock_spec, shelf_view)}
                            }
                        }
                            {
                                let ungrouped_bnt_items: Vec<BntAssetView> = grouped
                                    .ungrouped_bnt
                                    .iter()
                                    .filter(|a| a.kind == "item")
                                    .cloned()
                                    .collect();
                                let ungrouped_bnt_tokens: Vec<BntAssetView> = grouped
                                    .ungrouped_bnt
                                    .iter()
                                    .filter(|a| a.kind != "item")
                                    .cloned()
                                    .collect();
                                rsx! {
                                    if !ungrouped_bnt_items.is_empty() {
                                        section { class: "collect-items-section", "data-aeon-part": "ungrouped-bnt-items",
                                            h3 { class: "collect-section-title", "BNT items" }
                                            {bnt_items_list(&ungrouped_bnt_items, grid, &selected_bnt_set, nav_child, selected_bnt, selected_outpoints, dock_spec)}
                                        }
                                    }
                                    if !ungrouped_bnt_tokens.is_empty() {
                                        section {
                                            class: "collect-tokens-section",
                                            aria_label: "BNT tokens without an issuer",
                                            "data-aeon-part": "holdings",
                                            h3 { class: "collect-section-title", "Tokens" }
                                            TokenShelf {
                                                assets: ungrouped_bnt_tokens,
                                                view: cur_view.as_str().to_string(),
                                                selected_ids: Some(selected_bnt_set.clone()),
                                                on_toggle_select: Some(EventHandler::new(move |(aid, on): (String, bool)| {
                                                    set_bnt_selected(selected_bnt, selected_outpoints, dock_spec, &aid, on);
                                                })),
                                                on_open: move |id| nav_child.set(Some(NavChild::BntAssetDetails(id))),
                                            }
                                        }
                                    }
                                }
                            }
                    }
                    } else {
                        div { class: "friends-empty", "aria-busy": "true",
                            strong { "Loading collectables…" }
                        }
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// CollectableDetailsPanel.tsx
// ---------------------------------------------------------------------------

fn pretty_trait_value(raw: &str) -> String {
    let trimmed = raw.trim();
    if !trimmed.starts_with('[') && !trimmed.starts_with('{') {
        return raw.to_string();
    }
    if let Ok(serde_json::Value::Array(arr)) = serde_json::from_str::<serde_json::Value>(trimmed) {
        if let Some(serde_json::Value::Object(obj)) = arr.first() {
            if let (Some(dest), Some(pct_raw)) = (
                obj.get("destination").and_then(serde_json::Value::as_str),
                obj.get("percentage").and_then(serde_json::Value::as_f64),
            ) {
                let pct = if pct_raw <= 1.0 { pct_raw * 100.0 } else { pct_raw };
                let pct_str = if (pct.fract()).abs() < 1e-6 {
                    format!("{pct:.0}")
                } else {
                    format!("{pct:.1}")
                };
                return format!("{pct_str}% · {dest}");
            }
        }
    }
    raw.to_string()
}

/// Plain-markup port of the Aeon `MetricStrip` used for Traits / Details.
#[component]
fn TraitStrip(title: &'static str, rows: Vec<(String, String)>) -> Element {
    if rows.is_empty() {
        return rsx! {};
    }
    rsx! {
        div { class: "collectable-traits",
            span { class: "field-static-label", "{title}" }
            div { class: "collectable-trait-strip", "data-aeon-part": "root",
                for (i, (label, value)) in rows.into_iter().enumerate() {
                    {
                        let shown = pretty_trait_value(&value);
                        rsx! {
                            div { key: "{i}", "data-aeon-part": "chip",
                                span { "data-aeon-part": "value", title: "{shown}", "{shown}" }
                                span { "data-aeon-part": "label", "{label}" }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// TS `MetaRow`: label + click-to-copy mono value with copy icon.
#[component]
fn MetaRow(label: &'static str, value: String, toast: Signal<Option<ToastNotice>>) -> Element {
    let title = format!("Click to copy {}\n{value}", label.to_ascii_lowercase());
    let shown = truncate_mid(&value, 14);
    rsx! {
        dt { "{label}" }
        dd {
            button {
                r#type: "button",
                class: "mono collectable-meta-copy",
                title: "{title}",
                onclick: move |_| { crate::sound::click(); toast_copy(toast, &format!("{label} copied"), &value) },
                span { class: "collectable-meta-copy-text", "{shown}" }
                CopyIcon { size: 12 }
            }
        }
    }
}

fn data_url_bytes(url: &str) -> Option<(String, Vec<u8>)> {
    let rest = url.strip_prefix("data:")?;
    let (head, body) = rest.split_once(',')?;
    let mime = head.split(';').next().unwrap_or("").to_string();
    if !head.ends_with(";base64") {
        return None;
    }
    let bytes = base64::engine::general_purpose::STANDARD.decode(body).ok()?;
    Some((mime, bytes))
}

fn image_extension(mime: &str) -> &'static str {
    match mime {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/svg+xml" => "svg",
        "image/avif" => "avif",
        _ => "bin",
    }
}

fn safe_file_stem(name: &str) -> String {
    let stem: String = name
        .chars()
        .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
        .collect();
    let stem = stem.trim_matches('-');
    if stem.is_empty() {
        "collectable".to_string()
    } else {
        stem.to_string()
    }
}

/// Saves a data-URL image through the native save dialog.
pub(crate) fn save_image(art_url: String, name: String, mut toast: Signal<Option<ToastNotice>>) {
    let Some((mime, bytes)) = data_url_bytes(&art_url) else {
        toast.set(Some(ToastNotice {
            title: "Save failed".into(),
            body: Some("This image is not stored locally yet.".into()),
            tone: "error",
        }));
        return;
    };
    let ext = image_extension(&mime);
    let file_name = format!("{}.{ext}", safe_file_stem(&name));
    spawn(async move {
        let Some(path) = crate::platform::save_file_async(&file_name, Some("Image"), &[ext]).await
        else {
            return;
        };
        match std::fs::write(&path, &bytes) {
            Ok(()) => toast.set(Some(ToastNotice {
                title: "Image saved".into(),
                body: Some(file_name),
                tone: "success",
            })),
            Err(e) => toast.set(Some(ToastNotice {
                title: "Save failed".into(),
                body: Some(e.to_string()),
                tone: "error",
            })),
        }
    });
}

pub(crate) fn is_glb_model_item(mime: &str, art_url: Option<&str>) -> bool {
    let m = mime.to_ascii_lowercase();
    if m.contains("gltf") || m.contains("glb") {
        return true;
    }
    art_url.is_some_and(|u| {
        let low = u.to_ascii_lowercase();
        let path = low
            .split('?')
            .next()
            .unwrap_or(&low)
            .split('#')
            .next()
            .unwrap_or(&low);
        low.starts_with("data:model/gltf") || path.ends_with(".glb") || path.ends_with(".gltf")
    })
}

/// 1:1 port of `src/components/CollectableDetailsPanel.tsx` with CTAs baked into the WalletNav action bar.
#[component]
pub fn CollectableDetailsPanel(
    outpoint: String,
    chain: String,
    snap: WalletSnapshot,
    mut nav_child: Signal<Option<NavChild>>,
    mut dock_spec: Signal<Option<DockSpec>>,
    dock_trigger: Signal<DockTrigger>,
    toast: Signal<Option<ToastNotice>>,
) -> Element {
    let services = use_context::<Arc<AppServices>>();
    let last_seq = use_hook(|| std::rc::Rc::new(std::cell::Cell::new(dock_trigger.read().seq)));

    let item = snap.items.iter().find(|i| i.outpoint == outpoint).cloned();
    let art_url = item
        .as_ref()
        .and_then(|i| snap.item_art.get(&i.outpoint).map(|u| u.to_string()));

    let desired_dock = item.as_ref().map(|it| {
        let is_model = is_glb_model_item(&it.mime, art_url.as_deref());
        let burn = DockActionSpec::new("burn", "Burn item", ActionTone::Danger, ActionIcon::Fire)
            .short_label("Burn");
        let send = DockActionSpec::new("send", "Send item", ActionTone::Primary, ActionIcon::Send)
            .short_label("Send");
        if art_url.is_some() {
            DockSpec::three(
                "Collectable actions",
                burn,
                DockActionSpec::new(
                    "save-image",
                    if is_model { "Save model" } else { "Save image" },
                    ActionTone::Secondary,
                    ActionIcon::Download,
                )
                .short_label("Save"),
                send,
            )
        } else {
            DockSpec {
                aria_label: "Collectable actions",
                secondary: Some(burn),
                primary: send,
            }
        }
    });
    if *dock_spec.peek() != desired_dock {
        dock_spec.set(desired_dock);
    }

    {
        let out = outpoint.clone();
        let art = art_url.clone();
        let name = item.as_ref().map(|i| i.name.clone()).unwrap_or_default();
        let last_seq_eff = last_seq.clone();
        use_effect(move || {
            let trig = *dock_trigger.read();
            if trig.seq == last_seq_eff.get() {
                return;
            }
            last_seq_eff.set(trig.seq);
            match trig.action_id {
                "burn" => nav_child.set(Some(NavChild::BurnAsset(out.clone()))),
                "send" => nav_child.set(Some(NavChild::SendCollectable(out.clone()))),
                "save-image" => {
                    if let Some(ref a) = art {
                        save_image(a.clone(), name.clone(), toast);
                    }
                }
                _ => {}
            }
        });
    }

    let Some(item) = item else {
        return rsx! {
            div {
                class: "nav-child-panel collectable-details",
                "data-aeon-scope": "collectable-details",
                "data-aeon-state": "missing",
                EmptyState {
                    icon: Some(rsx! { CollectablesIcon { size: 28 } }),
                    title: "Item unavailable",
                    body: Some("This collectable is no longer in the wallet or could not be loaded.".into()),
                }
            }
        };
    };

    let meta = snap.item_meta.get(&item.outpoint).cloned().unwrap_or_default();
    let issuer = issuer_view_for(&item, &snap, &services, &chain);
    let (auth_label, auth_tone) = authenticity_display(&item.authenticity_status);
    let reason = non_empty(item.authenticity_reason.as_deref()).map(ToString::to_string);
    let auth_title = match (auth_tone, item.authenticity_status.trim()) {
        ("brc150", _) => "1sat tip-to-origin lineage verified".to_string(),
        (_, "invalid") => format!(
            "1sat lineage {}",
            reason.clone().unwrap_or_else(|| "could not be verified".into())
        ),
        _ => match reason {
            Some(ref r) => format!("Not proven yet — {r}"),
            None => {
                "Identity is a chain/indexer claim and has not been cryptographically proven"
                    .to_string()
            }
        },
    };

    let mut details: Vec<(String, String)> = Vec::new();
    if let Some(app) = non_empty(meta.app.as_deref()) {
        details.push(("App".into(), app.to_string()));
    }
    if let Some(t) = non_empty(meta.item_type.as_deref()) {
        details.push(("Type".into(), t.to_string()));
    }
    if let Some(t) = non_empty(meta.sub_type.as_deref()) {
        details.push(("Subtype".into(), t.to_string()));
    }
    if !item.mime.trim().is_empty() {
        details.push(("MIME".into(), item.mime.clone()));
    }
    details.extend(meta.extras.iter().cloned());

    let raw_issuer_key = non_empty(item.issuer_key.as_deref())
        .or_else(|| non_empty(meta.signer.as_deref()))
        .map(ToString::to_string);
    let resolved_issuer_id = issuer
        .as_ref()
        .filter(|v| matches!(v.state, "listed" | "verified" | "imitation" | "shared-name"))
        .and_then(|v| v.profile_id.clone());
    let issuer_key = resolved_issuer_id.clone().or_else(|| raw_issuer_key.clone());
    let signing_key = raw_issuer_key.filter(|raw| Some(raw) != resolved_issuer_id.as_ref());
    let issuer_label: &'static str = if meta.issuer_attested {
        "Issuer"
    } else {
        "Issuer claim"
    };
    let bap_id = non_empty(meta.bap_id.as_deref())
        .filter(|bid| Some(*bid) != issuer_key.as_deref())
        .map(ToString::to_string);
    let collection_id = non_empty(meta.collection_id.as_deref()).map(ToString::to_string);
    let app_line = non_empty(meta.app.as_deref()).map(ToString::to_string);

    let missing_issuer_profile = (non_empty(item.issuer_key.as_deref()).is_some() || bap_id.is_some())
        && issuer
            .as_ref()
            .is_some_and(|v| matches!(v.state, "key" | "claim" | "unconfirmed"));
    let issuer_trust_row = issuer
        .as_ref()
        .filter(|v| v.profile_id.is_some())
        .map(|v| (v.state, v.title()));
    let svc_sync = Arc::clone(&services);
    let mut toast_sync = toast;
    let is_glb_model = is_glb_model_item(&item.mime, art_url.as_deref());
    let now_ts = crate::state::now_ms();
    let item_txid_prefix = item.outpoint.split('.').next().unwrap_or("");
    let history_events: Vec<ItemHistoryEventView> = snap
        .activity
        .iter()
        .filter(|row| {
            row.txid.as_deref() == Some(item_txid_prefix)
                || row.title.contains(&item.name)
        })
        .take(25)
        .map(|row| ItemHistoryEventView {
            id: row.activity_id.clone(),
            kind: row.kind.clone(),
            title: row.title.clone(),
            detail: row
                .txid
                .as_deref()
                .map(|t| truncate_mid(t, 10))
                .unwrap_or_default(),
            when_label: Some(crate::state::format_relative_time(row.sort_ts_ms, now_ts)),
            contact_label: row.counterparty.clone(),
            asset_name: Some(item.name.clone()),
        })
        .collect();
    let art_for_copy = art_url.clone();

    rsx! {
        div {
            class: "nav-child-panel collectable-details",
            "data-aeon-scope": "collectable-details",
            "data-aeon-state": "ready",

            div {
                class: if is_glb_model {
                    "collectable-details-hero is-model"
                } else {
                    "collectable-details-hero"
                },
                div {
                    class: if is_glb_model {
                        "collectable-model-stage"
                    } else {
                        "collectable-media collectable-media-md"
                    },
                    if is_glb_model {
                        if let Some(ref art) = art_url {
                            DeferredModelViewer {
                                src: art.clone(),
                                alt: item.name.clone(),
                                on_open_external: Some(EventHandler::new({
                                    let svc_model = try_use_context::<Arc<AppServices>>();
                                    let model_alt = item.name.clone();
                                    move |u: String| {
                                        if let Some(ref svc) = svc_model {
                                            let _ = crate::ui::app_browser::open_url_with_preference(
                                                svc,
                                                &u,
                                                Some(&model_alt),
                                                None,
                                            );
                                        } else {
                                            let _ = crate::state::open_external_url(&u);
                                        }
                                    }
                                })),
                            }
                        } else {
                            span { class: "collectable-media-fallback", "aria-hidden": "true",
                                CollectablesIcon { size: 40 }
                            }
                        }
                    } else if let Some(ref art) = art_url {
                        ArtworkImage { class: "collectable-img", src: art.clone(), alt: item.name.clone(), width: 96, height: 96 }
                    } else {
                        span { class: "collectable-media-fallback", "aria-hidden": "true",
                            CollectablesIcon { size: 40 }
                        }
                    }
                }
                div { class: "collectable-details-copy",
                    h3 { class: "collectable-details-name", "{item.name}" }
                    if let Some(view) = issuer {
                        IssuerIdentityMark { view, class: Some("detail-issuer-mark".to_string()) }
                    }
                    if missing_issuer_profile {
                        button {
                            r#type: "button",
                            class: "btn btn-ghost",
                            style: "margin-top: 4px; align-self: flex-start;",
                            onclick: move |_| { crate::sound::click();
                                let svc = Arc::clone(&svc_sync);
                                spawn(async move {
                                    match crate::device_peer::sync_identities_from_connected_peers_manual(&svc).await {
                                        Ok(stats) => {
                                            let total = stats.profiles_added + stats.bap_packages_added + stats.cards_added;
                                            toast_sync.set(Some(ToastNotice {
                                                title: if total > 0 {
                                                    format!("Synced {total} identity record(s) from device")
                                                } else {
                                                    "No new profiles found on connected devices".into()
                                                },
                                                body: None,
                                                tone: if total > 0 { "success" } else { "info" },
                                            }));
                                        }
                                        Err(e) => toast_sync.set(Some(ToastNotice {
                                            title: "Device sync unavailable".into(),
                                            body: Some(e),
                                            tone: "error",
                                        })),
                                    }
                                });
                            },
                            "Sync profile from device"
                        }
                    }
                    if let Some(ref app) = app_line {
                        p { class: "collectable-details-app", "{app}" }
                    }
                    p {
                        class: "collectable-authenticity collectable-authenticity-{auth_tone}",
                        title: "{auth_title}",
                        if auth_tone == "brc150" {
                            VerifiedIcon { size: 14 }
                        } else {
                            WarningIcon { size: 14 }
                        }
                        span { "{auth_label}" }
                    }
                    div { class: "collectable-details-media-actions",
                        if !is_glb_model {
                            if let Some(ref art_copy) = art_for_copy {
                                {
                                    let val = art_copy.clone();
                                    rsx! {
                                        button {
                                            r#type: "button",
                                            class: "btn btn-ghost btn-icon",
                                            "data-aeon-part": "copy-image",
                                            onclick: move |_| { crate::sound::click(); toast_copy(toast, "Image copied", &val) },
                                            CopyIcon { size: 14 }
                                            span { "Copy image" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            TraitStrip { title: "Traits", rows: meta.traits.clone() }
            TraitStrip { title: "Details", rows: details }

            AssetHistoryList {
                events: history_events,
                on_open_event: Some(EventHandler::new(move |aid: String| {
                    nav_child.set(Some(NavChild::PaymentDetails(aid)));
                })),
            }

            dl { class: "collectable-details-meta",
                if let Some(key) = issuer_key {
                    MetaRow { label: issuer_label, value: key, toast }
                }
                if let Some(sk) = signing_key {
                    MetaRow { label: "Signing key", value: sk, toast }
                }
                if let Some(id) = bap_id {
                    MetaRow { label: "BAP attestation", value: id, toast }
                }
                if let Some((trust_state, trust_note)) = issuer_trust_row {
                    dt { "Verification" }
                    dd {
                        class: "detail-issuer-trust",
                        "data-aeon-part": "issuer-trust",
                        "data-aeon-state": trust_state,
                        "{trust_note}"
                    }
                }
                if let Some(cid) = collection_id {
                    MetaRow { label: "Collection", value: cid, toast }
                }
                MetaRow {
                    label: "ID tag",
                    value: format!("origin:{}", item.origin_outpoint.replace('.', "_")),
                    toast,
                }
                MetaRow { label: "Origin", value: item.origin_outpoint.clone(), toast }
                MetaRow { label: "Outpoint", value: item.outpoint.clone(), toast }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// SendCollectablePanel.tsx
// ---------------------------------------------------------------------------

fn pick_items(snap: &WalletSnapshot, outpoints: &[String]) -> Vec<ItemCardRow> {
    let mut seen = BTreeSet::new();
    outpoints
        .iter()
        .filter(|op| seen.insert(op.as_str()))
        .filter_map(|op| snap.items.iter().find(|i| &i.outpoint == op).cloned())
        .collect()
}

/// Exact width (px) for `n` overlapped 40px batch burn/send preview faces (12px overlap = 28px step).
pub(crate) fn burn_batch_width_px(face_count: usize) -> usize {
    let n = face_count.min(3);
    if n == 0 {
        48
    } else {
        40 + (n - 1) * 28
    }
}

fn preview_media(items: &[ItemCardRow], snap: &WalletSnapshot) -> Element {
    let shown: Vec<&ItemCardRow> = items.iter().take(3).collect();
    if shown.len() > 1 {
        let w = burn_batch_width_px(shown.len());
        let wrap_style = format!("width: {w}px; min-width: {w}px; max-width: {w}px; height: 44px;");
        return rsx! {
            span {
                class: "burn-hero-media burn-hero-media--batch",
                style: "{wrap_style}",
                "aria-hidden": "true",
                span { class: "burn-batch-preview", "aria-hidden": "true",
                    for (idx, item) in shown.into_iter().enumerate() {
                        {
                            let face_style = if idx == 0 {
                                format!("margin-left: 0px; z-index: {};", 3 - idx)
                            } else {
                                format!("margin-left: -12px; z-index: {};", 3 - idx)
                            };
                            rsx! {
                                span { key: "{item.outpoint}", class: "deferred-image", style: "{face_style}",
                                    if let Some(art) = snap.item_art.get(&item.outpoint) {
                                        ArtworkImage { src: art.to_string(), alt: item.name.clone(), width: 40, height: 40 }
                                    } else {
                                        CollectablesIcon { size: 20 }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        };
    }
    rsx! {
        for item in shown {
            div { class: "collectable-media collectable-media-sm", key: "{item.outpoint}",
                if let Some(art) = snap.item_art.get(&item.outpoint) {
                    ArtworkImage { class: "collectable-img", src: art.to_string(), alt: item.name.clone(), width: 48, height: 48 }
                } else {
                    span { class: "collectable-media-fallback", "aria-hidden": "true",
                        CollectablesIcon { size: 22 }
                    }
                }
            }
        }
    }
}

/// 1:1 port of `src/components/SendCollectablePanel.tsx` (single or batch) with CTAs in the dock.
#[component]
pub fn SendCollectablePanel(
    outpoints: Vec<String>,
    #[props(default = "main".to_string())] chain: String,
    snap: WalletSnapshot,
    mut nav_child: Signal<Option<NavChild>>,
    mut dock_spec: Signal<Option<DockSpec>>,
    dock_trigger: Signal<DockTrigger>,
    mut toast: Signal<Option<ToastNotice>>,
) -> Element {
    let services = use_context::<Arc<AppServices>>();
    let send_chart = use_aeon_machine::<AssetSendMachine>();
    let exec_chart = use_aeon_machine::<AsyncActionMachine>();
    let last_seq = use_hook(|| std::rc::Rc::new(std::cell::Cell::new(dock_trigger.peek().seq)));
    let mut show_contacts = use_signal(|| false);

    let items = pick_items(&snap, &outpoints);
    let batch = items.len() > 1;
    let send_state = send_chart.state();
    let send_ctx = send_chart.context();
    let raw_to = send_ctx.to.clone();
    let send_error = send_ctx.error.clone();
    let parsed = classify_recipient(&raw_to);
    let is_sending = matches!(exec_chart.state(), AsyncActionState::Busy);
    let is_failure = matches!(send_state, AssetSendState::Failure);
    let is_confirming = matches!(send_state, AssetSendState::Confirming | AssetSendState::Handoff);
    let state_attr = if is_sending {
        "sending".to_string()
    } else {
        send_chart.state_attr()
    };

    let friends = services.list_friends();
    let matching_friends = if !is_confirming
        && !is_failure
        && (raw_to.trim().starts_with('$') || raw_to.trim().starts_with('@') || parsed.is_none())
    {
        crate::ui_helpers::match_send_friends(&friends, &raw_to, *show_contacts.read(), 5)
    } else {
        Vec::new()
    };

    let desired_dock = (!items.is_empty()).then(|| {
        if is_failure {
            DockSpec {
                aria_label: "Collectable send failure actions",
                secondary: Some(DockActionSpec::new(
                    "cancel",
                    "Close",
                    ActionTone::Danger,
                    ActionIcon::Close,
                )),
                primary: DockActionSpec::new(
                    "back",
                    "Edit",
                    ActionTone::Primary,
                    ActionIcon::Back,
                ),
            }
        } else if is_confirming {
            DockSpec {
                aria_label: "Confirm collectable transfer",
                secondary: Some(
                    DockActionSpec::new(
                        "back",
                        "Back",
                        ActionTone::Secondary,
                        ActionIcon::Back,
                    )
                    .disabled(is_sending),
                ),
                primary: DockActionSpec::new(
                    "confirm",
                    if is_sending { "Sending…" } else { "Confirm" },
                    ActionTone::Primary,
                    ActionIcon::Check,
                )
                .disabled(is_sending),
            }
        } else {
            DockSpec {
                aria_label: "Collectable send actions",
                secondary: Some(DockActionSpec::new(
                    "cancel",
                    "Cancel",
                    ActionTone::Danger,
                    ActionIcon::Close,
                )),
                primary: DockActionSpec::new(
                    "review",
                    "Review",
                    ActionTone::Primary,
                    ActionIcon::Check,
                )
                .disabled(parsed.is_none()),
            }
        }
    });
    if *dock_spec.peek() != desired_dock {
        dock_spec.set(desired_dock);
    }

    let send_outpoints: Vec<String> = items.iter().map(|i| i.outpoint.clone()).collect();
    let first_item_name = items
        .first()
        .map(|i| i.name.clone())
        .unwrap_or_else(|| "Collectable".to_string());
    {
        let first = items.first().map(|i| i.outpoint.clone());
        let svc_send = Arc::clone(&services);
        use_effect(move || {
            let trig = *dock_trigger.read();
            if trig.seq == last_seq.get() {
                return;
            }
            last_seq.set(trig.seq);
            match trig.action_id {
                "cancel" => {
                    if matches!(exec_chart.peek_snapshot().value, AsyncActionState::Busy) {
                        return;
                    }
                    dock_spec.set(None);
                    match (batch, first.clone()) {
                        (false, Some(op)) => nav_child.set(Some(NavChild::CollectableDetails(op))),
                        _ => nav_child.set(None),
                    }
                }
                "review" => send_chart.send(AssetSendEvent::Review),
                "back" => {
                    if matches!(exec_chart.peek_snapshot().value, AsyncActionState::Busy) {
                        return;
                    }
                    exec_chart.send(AsyncActionEvent::Reset);
                    send_chart.send(AssetSendEvent::Back);
                }
                "confirm" => {
                    if matches!(exec_chart.peek_snapshot().value, AsyncActionState::Busy)
                        || !matches!(send_chart.peek_snapshot().value, AssetSendState::Confirming)
                        || send_outpoints.is_empty()
                    {
                        return;
                    }
                    let ctx = send_chart.peek_snapshot().context;
                    let to = ctx.to.trim().to_string();
                    if to.is_empty() {
                        send_chart.send(AssetSendEvent::Fail {
                            error: "Enter a recipient first.".into(),
                        });
                        return;
                    }
                    let rec_label = classify_recipient(&to)
                        .as_ref()
                        .map(RecipientKind::display_label)
                        .unwrap_or_else(|| to.clone());
                    exec_chart.send(AsyncActionEvent::Start {
                        action: "Sending…".into(),
                    });
                    let svc = Arc::clone(&svc_send);
                    let ops = send_outpoints.clone();
                    let count = ops.len();
                    let item_name = first_item_name.clone();
                    spawn(async move {
                        let svc_bg = Arc::clone(&svc);
                        let ops_bg = ops.clone();
                        let to_bg = to.clone();
                        let res = svc
                            .engine
                            .runtime_handle()
                            .spawn(async move {
                                svc_bg.transfer_collectables_async(&ops_bg, &to_bg, "").await
                            })
                            .await
                            .unwrap_or_else(|e| Err(format!("Send task failed: {e}")));
                        match res {
                            Ok(txid) => {
                                let short_txid = if txid.len() > 16 {
                                    format!("{}…{}", &txid[..8], &txid[txid.len() - 6..])
                                } else {
                                    txid
                                };
                                exec_chart.send(AsyncActionEvent::Succeed);
                                send_chart.send(AssetSendEvent::Confirm);
                                toast.set(Some(ToastNotice {
                                    title: if count == 1 {
                                        "Collectable sent".into()
                                    } else {
                                        format!("{count} collectables sent")
                                    },
                                    body: Some(if count == 1 {
                                        format!("{item_name} → {rec_label} · {short_txid}")
                                    } else {
                                        format!("To {rec_label} · {short_txid}")
                                    }),
                                    tone: "success",
                                }));
                                dock_spec.set(None);
                                nav_child.set(None);
                            }
                            Err(error) => {
                                exec_chart.send(AsyncActionEvent::Fail {
                                    error: error.clone(),
                                });
                                send_chart.send(AssetSendEvent::Fail { error });
                            }
                        }
                    });
                }
                _ => {}
            }
        });
    }

    if items.is_empty() {
        return rsx! {
            div {
                class: "nav-child-panel send-panel send-collectable-panel",
                "data-aeon-scope": "send-collectable",
                "data-aeon-state": "missing",
                EmptyState {
                    icon: Some(rsx! { CollectablesIcon { size: 22 } }),
                    title: "Item unavailable",
                    body: Some("This collectable is no longer in the wallet or could not be loaded.".into()),
                }
            }
        };
    }

    let issuers: Vec<IssuerView> = items
        .iter()
        .filter_map(|i| issuer_view_for(i, &snap, &services, &chain))
        .collect();
    let first = &items[0];
    let first_app = non_empty(
        snap.item_meta
            .get(&first.outpoint)
            .and_then(|m| m.app.as_deref()),
    )
    .map(ToString::to_string);
    let recipient_label = parsed
        .as_ref()
        .map(RecipientKind::display_label)
        .unwrap_or_else(|| raw_to.clone());

    rsx! {
        div {
            class: "nav-child-panel send-panel send-collectable-panel",
            "data-aeon-scope": "send-collectable",
            "data-aeon-state": "{state_attr}",

            if is_failure {
                div { class: "send-stage send-stage-failure",
                    div { class: "send-stage-body send-stage-body-center",
                        p { class: "send-status-title", "Couldn’t send" }
                        p { class: "error send-failure-error", role: "alert",
                            "{send_error.as_deref().unwrap_or(\"The transfer was refused.\")}"
                        }
                    }
                }
            } else if !is_confirming {
                div { class: "send-stage send-stage-edit",
                    div { class: "send-layout",
                        div { class: "send-amount-hero send-collectable-hero",
                            div { class: "send-collectable-preview",
                                {preview_media(&items, &snap)}
                                div {
                                    p { class: "send-eyebrow",
                                        if batch { "Send {items.len()} collectables" } else { "Send collectable" }
                                    }
                                    strong { class: "collectable-details-name",
                                        if batch { "{items.len()} selected" } else { "{first.name}" }
                                    }
                                    AssetIssuers { views: issuers.clone() }
                                    if !batch {
                                        if let Some(ref app) = first_app {
                                            p { class: "collectable-details-app", "{app}" }
                                        }
                                    }
                                }
                            }
                        }

                        div { class: "send-side",
                            div { class: "field friend-recipient-field send-to-field",
                                label { r#for: "collectable-to", "To" }
                                div { class: "send-to-input",
                                    input {
                                        id: "collectable-to",
                                        placeholder: "Friend, $handle, address, or wallet key",
                                        autocomplete: "off",
                                        spellcheck: false,
                                        value: "{raw_to}",
                                        onfocus: move |_| show_contacts.set(true),
                                        onclick: move |_| { crate::sound::click(); show_contacts.set(true) },
                                        oninput: move |e| {
                                            send_chart.send(AssetSendEvent::Edit {
                                                to: Some(e.value()),
                                                quantity: None,
                                                friend_label: Some(None),
                                                payee_identity_key: Some(None),
                                            });
                                        },
                                    }
                                }
                                if let Some(ref kind) = parsed {
                                    p { class: "send-resolved", aria_live: "polite",
                                        "Sending to "
                                        strong { "{kind.display_label()}" }
                                    }
                                } else if !raw_to.trim().is_empty() && matching_friends.is_empty() {
                                    p { class: "error", role: "status",
                                        "Enter a valid BSV address, $handle, or wallet key."
                                    }
                                }
                                if !matching_friends.is_empty() {
                                    ul { class: "friend-suggest-list send-friend-suggest", role: "listbox",
                                        for friend in matching_friends {
                                            {
                                                let target = crate::ui_helpers::send_friend_target(&friend);
                                                let subtitle = crate::ui_helpers::send_friend_subtitle(&friend);
                                                let flabel = friend.label.clone();
                                                let fik = friend.identity_key.clone();
                                                rsx! {
                                                    li { key: "{friend.id}",
                                                        button {
                                                            r#type: "button",
                                                            class: "friend-suggest-item",
                                                            onclick: move |_| { crate::sound::click();
                                                                show_contacts.set(false);
                                                                send_chart.send(AssetSendEvent::Edit {
                                                                    to: Some(target.clone()),
                                                                    quantity: None,
                                                                    friend_label: Some(Some(flabel.clone())),
                                                                    payee_identity_key: Some(Some(fik.clone())),
                                                                });
                                                            },
                                                            span { class: "friend-suggest-copy",
                                                                strong { "{friend.label}" }
                                                                span { class: "mono", "{subtitle}" }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            } else {
                div { class: "send-stage send-stage-confirm",
                    div { class: "send-layout send-layout-confirm",
                        div { class: "send-amount-hero send-collectable-hero",
                            div { class: "send-collectable-preview",
                                {preview_media(&items, &snap)}
                                div {
                                    p { class: "send-eyebrow", "You’re sending" }
                                    strong { class: "collectable-details-name",
                                        if batch { "{items.len()} collectables" } else { "{first.name}" }
                                    }
                                    AssetIssuers { views: issuers }
                                }
                            }
                        }
                        div { class: "send-side",
                            p { class: "send-confirm-to",
                                "to "
                                strong { "{recipient_label}" }
                            }
                            if recipient_label != raw_to {
                                p { class: "mono send-confirm-address", "{raw_to}" }
                            }
                            p {
                                class: "send-confirm-note",
                                "data-aeon-state": if is_sending { "sending" } else { "ready" },
                                if is_sending {
                                    "Signing and broadcasting collectable transfer…"
                                } else {
                                    "Ready to sign and broadcast collectable transfer."
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// BurnAssetPanel.tsx
// ---------------------------------------------------------------------------

/// TS `estimateBurnEconomics` (`src/wallet/burnEconomics.ts`) at the default 100 sat/kB.
struct BurnEconomics {
    gross_asset_sats: u64,
    protocol_output_sats: u64,
    recoverable_sats: u64,
    estimated_fee_sats: u64,
}

fn estimate_burn_economics(
    input_count: u64,
    protocol_output_count: u64,
    recovery_output: bool,
    gross_asset_sats: Option<u64>,
) -> BurnEconomics {
    let gross = gross_asset_sats.unwrap_or(input_count);
    let protocol = protocol_output_count;
    let outputs = protocol_output_count + u64::from(recovery_output);
    let bytes = 10 + input_count * 148 + outputs * 180;
    BurnEconomics {
        gross_asset_sats: gross,
        protocol_output_sats: protocol,
        recoverable_sats: gross.saturating_sub(protocol),
        estimated_fee_sats: bytes.saturating_mul(handcash_engine::send::DEFAULT_SAT_PER_KB).div_ceil(1000),
    }
}

/// 1:1 port of `src/components/BurnAssetPanel.tsx` (`BurnCollectablePanel` /
/// `BurnCollectablesPanel` inside `BurnShell`) with CTAs in the dock.
#[component]
pub fn BurnAssetPanel(
    outpoints: Vec<String>,
    #[props(default = "main".to_string())] chain: String,
    snap: WalletSnapshot,
    mut nav_child: Signal<Option<NavChild>>,
    mut dock_spec: Signal<Option<DockSpec>>,
    dock_trigger: Signal<DockTrigger>,
    mut toast: Signal<Option<ToastNotice>>,
) -> Element {
    let services = use_context::<Arc<AppServices>>();
    let burn_chart = use_aeon_machine::<AssetBurnUiMachine>();
    use_hook(move || {
        burn_chart.send(AssetBurnUiEvent::Open { amount: None });
    });
    let last_seq = use_hook(|| std::rc::Rc::new(std::cell::Cell::new(dock_trigger.peek().seq)));

    let wanted: BTreeSet<&str> = outpoints.iter().map(String::as_str).collect();
    let items = pick_items(&snap, &outpoints);
    let batch = wanted.len() > 1;
    let complete = !items.is_empty() && items.len() == wanted.len();
    let burn_state = burn_chart.state();
    let burn_error = burn_chart.context().error.clone();
    let is_burning = matches!(burn_state, AssetBurnUiState::Burning | AssetBurnUiState::Done);
    let is_failure = matches!(burn_state, AssetBurnUiState::Failure);
    let is_confirming = matches!(burn_state, AssetBurnUiState::Confirming) || is_burning;
    let state_attr = burn_chart.state_attr();

    let desired_dock = complete.then(|| {
        if is_failure {
            DockSpec {
                aria_label: "Burn failure actions",
                secondary: Some(DockActionSpec::new(
                    "cancel",
                    "Close",
                    ActionTone::Danger,
                    ActionIcon::Close,
                )),
                primary: DockActionSpec::new(
                    "back",
                    "Edit",
                    ActionTone::Primary,
                    ActionIcon::Check,
                ),
            }
        } else if is_confirming {
            DockSpec {
                aria_label: "Confirm permanent burn",
                secondary: Some(
                    DockActionSpec::new(
                        "back",
                        "Back",
                        ActionTone::Secondary,
                        ActionIcon::Back,
                    )
                    .disabled(is_burning),
                ),
                primary: DockActionSpec::new(
                    "confirm-burn",
                    if is_burning { "Burning…" } else { "Confirm burn" },
                    ActionTone::Danger,
                    ActionIcon::Fire,
                )
                .disabled(is_burning),
            }
        } else {
            DockSpec {
                aria_label: "Review burn",
                secondary: Some(DockActionSpec::new(
                    "cancel",
                    "Cancel",
                    ActionTone::Danger,
                    ActionIcon::Close,
                )),
                primary: DockActionSpec::new(
                    "review",
                    "Review",
                    ActionTone::Danger,
                    ActionIcon::Check,
                ),
            }
        }
    });
    if *dock_spec.peek() != desired_dock {
        dock_spec.set(desired_dock);
    }

    let burn_outpoints: Vec<String> = items.iter().map(|i| i.outpoint.clone()).collect();
    let recovered_for_burn = if batch {
        estimate_burn_economics(items.len() as u64, 0, true, Some(items.len() as u64)).recoverable_sats
    } else {
        estimate_burn_economics(1, 0, true, None).recoverable_sats
    };
    {
        let first = items.first().map(|i| i.outpoint.clone());
        let svc_burn = Arc::clone(&services);
        use_effect(move || {
            let trig = *dock_trigger.read();
            if trig.seq == last_seq.get() {
                return;
            }
            last_seq.set(trig.seq);
            match trig.action_id {
                "cancel" => {
                    dock_spec.set(None);
                    match (batch, first.clone()) {
                        (false, Some(op)) => nav_child.set(Some(NavChild::CollectableDetails(op))),
                        _ => nav_child.set(None),
                    }
                }
                "review" => burn_chart.send(AssetBurnUiEvent::Review),
                "back" => burn_chart.send(AssetBurnUiEvent::Back),
                "confirm-burn" => {
                    // Irreversible burn requires explicit Confirming state and verified Burning transition (`HC-S33-02`).
                    if burn_chart.peek_snapshot().value != AssetBurnUiState::Confirming
                        || burn_outpoints.is_empty()
                    {
                        return;
                    }
                    burn_chart.send(AssetBurnUiEvent::Confirm);
                    if burn_chart.peek_snapshot().value != AssetBurnUiState::Burning {
                        return;
                    }
                    let svc = Arc::clone(&svc_burn);
                    let ops = burn_outpoints.clone();
                    let count = ops.len();
                    let rec_sats = recovered_for_burn;
                    spawn(async move {
                        let svc_bg = Arc::clone(&svc);
                        let ops_bg = ops.clone();
                        let res = svc
                            .engine
                            .runtime_handle()
                            .spawn(async move { svc_bg.burn_collectables_async(&ops_bg, "").await })
                            .await
                            .unwrap_or_else(|e| Err(format!("Burn task failed: {e}")));
                        match res {
                            Ok(txid) => {
                                let short_txid = if txid.len() > 16 {
                                    format!("{}…{}", &txid[..8], &txid[txid.len() - 6..])
                                } else {
                                    txid.clone()
                                };
                                burn_chart.send(AssetBurnUiEvent::Success {
                                    txid,
                                    recovered_satoshis: rec_sats,
                                });
                                toast.set(Some(ToastNotice {
                                    title: if count == 1 {
                                        "Collectable burned".into()
                                    } else {
                                        format!("{count} collectables burned")
                                    },
                                    body: Some(format!(
                                        "{} physical sats recovered · {short_txid}",
                                        group_thousands(rec_sats)
                                    )),
                                    tone: "success",
                                }));
                                dock_spec.set(None);
                                nav_child.set(None);
                            }
                            Err(error) => {
                                burn_chart.send(AssetBurnUiEvent::Fail { error });
                            }
                        }
                    });
                }
                _ => {}
            }
        });
    }

    if !complete {
        let (title, body) = if batch {
            (
                "Some items are no longer available",
                "Return to Collect and choose items still held by this wallet.",
            )
        } else {
            (
                "Item not on this device",
                "This collectable is no longer held by this wallet.",
            )
        };
        return rsx! {
            div {
                class: "nav-child-panel send-panel burn-panel",
                "data-aeon-scope": "asset-burn",
                "data-aeon-state": "missing",
                EmptyState {
                    icon: Some(rsx! { CollectablesIcon { size: 28 } }),
                    title: title,
                    body: Some(body.to_string()),
                }
            }
        };
    }

    let issuers: Vec<IssuerView> = items
        .iter()
        .filter_map(|i| issuer_view_for(i, &snap, &services, &chain))
        .collect();
    let first = &items[0];
    let n = items.len();
    let economics = if batch {
        estimate_burn_economics(n as u64, 0, true, Some(n as u64))
    } else {
        estimate_burn_economics(1, 0, true, None)
    };
    let (eyebrow, title, subtitle, amount_label, confirm_subtitle) = if batch {
        (
            "Burn collectables".to_string(),
            format!("{n} selected items"),
            "One permanent on-chain action".to_string(),
            format!("{n} collectables"),
            "Every selected item and its BRC-150 lineage",
        )
    } else {
        let app = non_empty(
            snap.item_meta
                .get(&first.outpoint)
                .and_then(|m| m.app.as_deref()),
        );
        (
            "Burn collectable".to_string(),
            first.name.clone(),
            match app {
                Some(app) => format!("{app} · one of a kind"),
                None => "One of a kind".to_string(),
            },
            first.name.clone(),
            "This item, and its BRC-150 lineage with it",
        )
    };
    let recovered = economics.recoverable_sats;
    let fee = economics.estimated_fee_sats;
    let net_sign = if recovered >= fee { "+" } else { "−" };
    let net_abs = recovered.abs_diff(fee);
    let first_art = snap.item_art.get(&first.outpoint).map(|u| u.to_string());

    rsx! {
        div {
            class: "nav-child-panel send-panel burn-panel",
            "data-aeon-scope": "asset-burn",
            "data-aeon-state": "{state_attr}",

            if is_failure {
                div { class: "send-stage send-stage-failure",
                    div { class: "send-stage-body send-stage-body-center",
                        p { class: "send-status-title", "Couldn’t burn" }
                        p { class: "error send-failure-error", role: "alert",
                            "{burn_error.as_deref().unwrap_or(\"The burn was refused.\")}"
                        }
                    }
                }
            } else {
            div { class: if is_confirming { "send-stage send-stage-confirm" } else { "send-stage send-stage-edit" },
                div { class: if is_confirming { "send-layout send-layout-confirm" } else { "send-layout" },
                    div { class: "send-amount-hero send-collectable-hero",
                        div { class: "send-collectable-preview",
                            {
                                let batch_media_style = if batch {
                                    let w = burn_batch_width_px(items.len());
                                    format!("width: {w}px; min-width: {w}px; max-width: {w}px; height: 44px;")
                                } else {
                                    String::new()
                                };
                                rsx! {
                                    span {
                                        class: if batch { "burn-hero-media burn-hero-media--batch" } else { "burn-hero-media" },
                                        style: "{batch_media_style}",
                                        "aria-hidden": "true",
                                        if batch {
                                            span { class: "burn-batch-preview", "aria-hidden": "true",
                                                for (idx, item) in items.iter().take(3).enumerate() {
                                                    {
                                                        let face_style = if idx == 0 {
                                                            format!("margin-left: 0px; z-index: {};", 3 - idx)
                                                        } else {
                                                            format!("margin-left: -12px; z-index: {};", 3 - idx)
                                                        };
                                                        rsx! {
                                                            span { key: "{item.outpoint}", class: "deferred-image", style: "{face_style}",
                                                                if let Some(art) = snap.item_art.get(&item.outpoint) {
                                                                    ArtworkImage { src: art.to_string(), width: 40, height: 40 }
                                                                } else {
                                                                    CollectablesIcon { size: 20 }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        } else if let Some(ref art) = first_art {
                                            ArtworkImage { class: "burn-hero-image", src: art.clone(), alt: first.name.clone(), width: 48, height: 48 }
                                        } else {
                                            span { class: "burn-hero-model", "aria-hidden": "true",
                                                CollectablesIcon { size: 26 }
                                            }
                                        }
                                    }
                                }
                            }
                            div {
                                p { class: "send-eyebrow burn-eyebrow",
                                    FireIcon { size: 12 }
                                    if is_confirming { "You’re burning" } else { "{eyebrow}" }
                                }
                                strong { class: "collectable-details-name",
                                    if is_confirming { "{amount_label}" } else { "{title}" }
                                }
                                AssetIssuers { views: issuers }
                                if !is_confirming {
                                    p { class: "collectable-details-app", "{subtitle}" }
                                }
                            }
                        }
                    }

                    div { class: "send-side",
                        if is_confirming {
                            p { class: "send-confirm-to", "{confirm_subtitle}" }
                        }
                        dl { class: "burn-breakdown",
                            if !is_confirming {
                                div {
                                    dt { "Asset sats selected" }
                                    dd { "{group_thousands(economics.gross_asset_sats)} sats" }
                                }
                                div {
                                    dt { "Protocol outputs" }
                                    dd { "{group_thousands(economics.protocol_output_sats)} sats" }
                                }
                            }
                            div {
                                dt { "Recovered to Pay" }
                                dd { "{group_thousands(recovered)} sats" }
                            }
                            div {
                                dt { "Network fee" }
                                dd { "about {group_thousands(fee)} sats" }
                            }
                            div { class: "burn-breakdown-net",
                                dt { "Effect on Pay" }
                                dd { "{net_sign}{group_thousands(net_abs)} sats" }
                            }
                        }
                        if is_confirming {
                            p { class: "burn-note",
                                "Destroyed on chain for good — no undo, and History backup cannot bring it back."
                            }
                        } else {
                            p { class: "burn-note",
                                "Only eligible physical sats come back as wallet change. The asset itself ends here."
                            }
                        }
                    }
                }
            }
            }
        }
    }
}

#[cfg(test)]
mod burn_economics_ts_port_tests {
    use super::*;

    #[cfg(feature = "aeon")]
    fn native_collectables_layout() -> Element {
        let nav_child = use_hook(|| Signal::new(None::<NavChild>));
        let selected = use_hook(|| Signal::new(BTreeSet::<String>::new()));
        let items: Vec<_> = (0..12).map(|i| ItemCardRow {
            outpoint: format!("synthetic:{i}"),
            origin_outpoint: format!("synthetic:{i}"),
            basket: "1sat".into(),
            authenticity_status: "unproven".into(),
            authenticity_reason: None, verified_at_ms: None, issuer_key: None,
            name: if i % 2 == 0 {
                format!("Very Long Collectable Series Name That Must Not Overflow Card #{i}")
            } else {
                format!("Collectable {i}")
            }, mime: "image/png".into(),
            art_blob_hash: None, sort_key: i,
        }).collect();
        let css = &*crate::css_scope::SCOPED_SHEETS;
        let theme = crate::theme::build_theme_override_css(&crate::theme::ResolvedTheme::dark_handcash());
        let art = format!("data:image/svg+xml;base64,{}", base64::engine::general_purpose::STANDARD.encode(
            br##"<svg xmlns="http://www.w3.org/2000/svg" width="128" height="128"><rect width="128" height="128" fill="red"/></svg>"##));
        rsx! {
            style { "{css}" }
            style { "{theme}" }
            div { class: "hc-root", "data-hc": "", "data-aeon-mode": "dark",
                div { class: "nav-section-body nav-section-with-scroll", "data-aeon-scope": "collectables", "data-aeon-state": "view", style: "width: 760px; height: 600px;",
                    div { class: "nav-section-scroll-body",
                    section { class: "collect-items-section",
                    div { class: "collect-collections",
                        for shelf in 0..6 {
                            section { class: "collect-collection", key: "{shelf}",
                                div { class: "collect-collection-head",
                                    button { class: "collect-collection-trigger",
                                        span { class: "collect-issuer-icon", "Art" }
                                        span { class: "collect-collection-body", "Collection {shelf}" }
                                        span { class: "collect-collection-indicator", "⌄" }
                                    }
                                }
                                div { class: "collect-collection-body-content",
                                    div { class: "collect-nested-collection",
                                        h3 { class: "collect-section-title", "Pixel Foxes" }
                                        ul { class: "collection-grid collectables-grid",
                                            for item in items.iter().skip(shelf * 2).take(2) {
                                                {collect_grid_card(item, Some(art.clone()), false, nav_child, selected, None)}
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        }
        }
    }

    #[cfg(feature = "aeon")]
    #[test]
    fn native_collectables_shelves_and_cards_have_content_height() {
        use aeon_native::{layout::LayoutEngine, mutations::TreeMutationWriter, tree::AeonTree};
        let mut dom = VirtualDom::new(native_collectables_layout);
        let mut tree = AeonTree::new();
        dom.rebuild(&mut TreeMutationWriter::new(&mut tree));
        let tokens = aeon_native::theme::tokens_for(aeon_native::AeonTheme::Emerald, aeon_native::AeonMode::Dark);
        let mut engine = LayoutEngine::new();
        let start = std::time::Instant::now();
        let layout = engine.compute(&tree.nodes, tree.root, 1120.0, 760.0, &tokens);
        eprintln!("collectables native layout: {:?}", start.elapsed());
        for node in tree.nodes.iter().flatten() {
            let class = node.attr("class").unwrap_or("");
            if class == "collect-collection" || class.contains("collection-grid-card") || class == "collectable-media" {
                let rect = layout.get(node.id).unwrap().abs_rect;
                assert!(rect.height >= 40.0, "collapsed {class}: {rect:?}");
                if class.contains("collection-grid-card") {
                    let mut parent = node.parent;
                    while let Some(id) = parent {
                        let ancestor = tree.get(id).unwrap();
                        if ancestor.attr("class") == Some("collect-collection") {
                            let shelf = layout.get(id).unwrap().abs_rect;
                            assert!(rect.y >= shelf.y && rect.y + rect.height <= shelf.y + shelf.height + 1.0,
                                "card clipped by shelf: card={rect:?}, shelf={shelf:?}");
                        }
                        parent = ancestor.parent;
                    }
                }
                if class == "collectable-media" {
                    assert!((rect.height - rect.width).abs() < 2.0, "media must be square: {rect:?}");
                }
            }
        }
        let mut cards: Vec<_> = tree.nodes.iter().flatten()
            .filter(|n| n.attr("class").unwrap_or("").contains("collection-grid-card"))
            .map(|n| layout.get(n.id).unwrap().abs_rect).collect();
        assert_eq!(cards.len(), 12);
        cards.sort_by(|a, b| a.y.total_cmp(&b.y).then(a.x.total_cmp(&b.x)));
        assert_eq!(cards[0].y, cards[1].y, "cards must share a grid row");
        assert!(cards[1].x > cards[0].x, "grid must not collapse to one column");
        let last = cards.last().unwrap();
        assert!(last.y + last.height > 600.0, "content must overflow the viewport");

        let mut session = aeon_native::AeonNativeSession::new(native_collectables_layout, 1120.0, 760.0);
        let start = std::time::Instant::now();
        for _ in 0..10 {
            assert!(session.dispatch_wheel(50.0, 300.0, 0.0, -10.0));
        }
        eprintln!("collectables 10 scroll frames: {:?}", start.elapsed());
    }

    #[test]
    fn section_pagination_caps_large_collections() {
        let mut limits = BTreeMap::new();
        assert_eq!(section_visible_count(&limits, "shelf:a", 500), ITEMS_PAGE_SIZE);
        assert_eq!(section_visible_count(&limits, "shelf:a", 12), 12);
        limits.insert("shelf:a".to_string(), ITEMS_PAGE_SIZE * 2);
        assert_eq!(section_visible_count(&limits, "shelf:a", 500), ITEMS_PAGE_SIZE * 2);
    }

    #[cfg(feature = "aeon")]
    #[test]
    fn native_collectables_cards_and_actions_do_not_overlap() {
        use aeon_native::{layout::LayoutEngine, mutations::TreeMutationWriter, tree::AeonTree};
        let mut dom = VirtualDom::new(native_collectables_layout);
        let mut tree = AeonTree::new();
        dom.rebuild(&mut TreeMutationWriter::new(&mut tree));
        let tokens = aeon_native::theme::tokens_for(aeon_native::AeonTheme::Emerald, aeon_native::AeonMode::Dark);
        let mut engine = LayoutEngine::new();
        let layout = engine.compute(&tree.nodes, tree.root, 1120.0, 760.0, &tokens);

        for node in tree.nodes.iter().flatten() {
            let class = node.attr("class").unwrap_or("");
            assert!(!class.contains("collectable-send-label"), "grid send button must not render unclipped text label");
            if class.contains("collection-grid-card") {
                let card = layout.get(node.id).unwrap().abs_rect;
                let mut select_rect = None;
                let mut send_rect = None;
                for other in tree.nodes.iter().flatten() {
                    let mut p = other.parent;
                    let mut inside = false;
                    while let Some(id) = p {
                        if id == node.id {
                            inside = true;
                            break;
                        }
                        p = tree.get(id).and_then(|n| n.parent);
                    }
                    if !inside {
                        continue;
                    }
                    let oc = other.attr("class").unwrap_or("");
                    let Some(rect) = layout.get(other.id).map(|l| l.abs_rect) else {
                        continue;
                    };
                    if oc.contains("collection-grid-name") {
                        assert!(
                            rect.x >= card.x - 1.0 && rect.x + rect.width <= card.x + card.width + 1.0,
                            "card name overflows card: name={rect:?}, card={card:?}"
                        );
                    }
                    if oc.contains("collect-select--inline") {
                        select_rect = Some(rect);
                    }
                    if oc.contains("collectable-send-btn") {
                        send_rect = Some(rect);
                    }
                }
                let sel = select_rect.expect("card must have select box");
                let snd = send_rect.expect("card must have send button");
                assert!(
                    sel.x + sel.width <= snd.x + 0.5,
                    "card select and send buttons overlap: select={sel:?}, send={snd:?}"
                );
            }
        }

        let mut cards: Vec<_> = tree.nodes.iter().flatten()
            .filter(|n| n.attr("class").unwrap_or("").contains("collection-grid-card"))
            .map(|n| layout.get(n.id).unwrap().abs_rect)
            .collect();
        cards.sort_by(|a, b| a.y.total_cmp(&b.y).then(a.x.total_cmp(&b.x)));
        for pair in cards.windows(2) {
            if (pair[0].y - pair[1].y).abs() < 1.0 {
                assert!(
                    pair[0].x + pair[0].width <= pair[1].x + 0.5,
                    "adjacent grid cards overlap: left={:?}, right={:?}", pair[0], pair[1]
                );
            }
        }
    }

    #[cfg(feature = "aeon")]
    #[test]
    fn native_facepiles_do_not_overlap_folder_text_and_permission_modal_is_visible() {
        use aeon_native::{layout::LayoutEngine, mutations::TreeMutationWriter, tree::AeonTree};
        fn facepile_and_modal_scene() -> Element {
            let css = &*crate::css_scope::SCOPED_SHEETS;
            let theme = crate::theme::build_theme_override_css(&crate::theme::ResolvedTheme::dark_handcash());
            let modal = crate::ui::permissions::PendingPromptView {
                id: 1,
                kind: "connect".into(),
                origin: "https://market.handcash.io".into(),
                app_name: "market.handcash.io".into(),
                method: "waitForAuthentication".into(),
                title: "Connect to market.handcash.io".into(),
                summary: "market.handcash.io wants to connect to this wallet.".into(),
                details: vec![],
                grant_duration: "month".into(),
                amount_primary: None,
                amount_secondary: None,
                amount_label: None,
                amount_note: None,
                item_outpoint: None,
                token_id: None,
                item_name: None,
                item_image_url: None,
                preview_kind: None,
                monthly_cap: None,
                signing_required: false,
            };
            rsx! {
                style { "{css}" }
                style { "{theme}" }
                div { class: "hc-root", "data-hc": "", "data-aeon-mode": "dark",
                    div { class: "app-shell", style: "width: 1120px; height: 760px;",
                        div { class: "collect-collections", style: "width: 720px;",
                            for count in 1..=4usize {
                                {
                                    let faces: Vec<(String, Option<SharedArtworkSrc>)> = (0..count)
                                        .map(|i| (format!("out:{count}:{i}"), None))
                                        .collect();
                                    rsx! {
                                        section { class: "collect-collection", key: "{count}",
                                            div { class: "collect-collection-head",
                                                button { class: "collect-collection-trigger",
                                                    CollectFacepile { faces: FacepileList(Arc::new(faces)) }
                                                    span { class: "collect-collection-body",
                                                        strong { class: "collect-collection-name",
                                                            span { class: "collect-collection-name-text", "Folder With {count} Items" }
                                                        }
                                                        span { class: "collect-collection-meta", "{count} items" }
                                                    }
                                                    span { class: "collect-collection-indicator", "⌄" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        crate::ui::permissions::ConnectPermissionDialog { pending: Some(modal) }
                    }
                }
            }
        }

        let mut dom = VirtualDom::new(facepile_and_modal_scene);
        let mut tree = AeonTree::new();
        dom.rebuild(&mut TreeMutationWriter::new(&mut tree));
        let tokens = aeon_native::theme::tokens_for(aeon_native::AeonTheme::Emerald, aeon_native::AeonMode::Dark);
        let mut engine = LayoutEngine::new();
        let layout = engine.compute(&tree.nodes, tree.root, 1120.0, 760.0, &tokens);

        let triggers: Vec<_> = tree.nodes.iter().flatten()
            .filter(|n| n.attr("class") == Some("collect-collection-trigger"))
            .collect();
        assert_eq!(triggers.len(), 4);
        for trigger in triggers {
            let mut facepile_rect = None;
            let mut body_rect = None;
            let mut face_rects = Vec::new();
            for other in tree.nodes.iter().flatten() {
                let mut p = other.parent;
                let mut inside = false;
                while let Some(id) = p {
                    if id == trigger.id {
                        inside = true;
                        break;
                    }
                    p = tree.get(id).and_then(|n| n.parent);
                }
                if !inside { continue; }
                let cls = other.attr("class").unwrap_or("");
                let Some(rect) = layout.get(other.id).map(|l| l.abs_rect) else { continue; };
                if cls == "collect-facepile" {
                    facepile_rect = Some(rect);
                } else if cls == "collect-facepile-face" {
                    face_rects.push(rect);
                } else if cls == "collect-collection-body" {
                    body_rect = Some(rect);
                }
            }
            let fp = facepile_rect.expect("trigger must contain facepile");
            let body = body_rect.expect("trigger must contain folder body");
            assert!(!face_rects.is_empty(), "facepile must contain faces");
            assert!(
                fp.x + fp.width <= body.x + 0.5,
                "facepile overlaps folder text: facepile={fp:?}, body={body:?}"
            );
            for fr in face_rects {
                assert!(
                    fr.x + fr.width <= body.x + 0.5,
                    "facepile face overlaps folder text: face={fr:?}, body={body:?}"
                );
            }
        }

        // Verify permission backdrop + modal are visible inside the 1120x760 viewport.
        let backdrop = tree.nodes.iter().flatten()
            .find(|n| n.attr("class").unwrap_or("").contains("permission-backdrop"))
            .and_then(|n| layout.get(n.id).map(|l| l.abs_rect))
            .expect("permission backdrop must render");
        let modal_rect = tree.nodes.iter().flatten()
            .find(|n| n.attr("class").unwrap_or("").contains("permission-modal"))
            .and_then(|n| layout.get(n.id).map(|l| l.abs_rect))
            .expect("permission modal must render");
        assert!(backdrop.width >= 1100.0 && backdrop.height >= 700.0, "backdrop must cover viewport: {backdrop:?}");
        assert!(modal_rect.width >= 300.0 && modal_rect.height >= 150.0, "modal must have visible size: {modal_rect:?}");
        assert!(modal_rect.x >= 0.0 && modal_rect.y >= 0.0 && modal_rect.y + modal_rect.height <= 760.5,
            "modal must sit inside viewport: {modal_rect:?}");
    }

    #[test]
    fn authenticity_display_requires_a_protocol_verdict() {
        for status in ["brc150", "proven_brc150", "brc156"] {
            assert_eq!(authenticity_display(status).1, "brc150");
        }
        for status in ["verified", "proven", "indexer", "unproven", "marker", "unknown"] {
            assert_eq!(authenticity_display(status).1, "unproven");
        }
    }

    // Ported 1:1 from `src/wallet/burnEconomics.test.ts`
    #[test]
    fn separates_token_protocol_outputs_from_physical_sats_recovered() {
        let preview = estimate_burn_economics(3, 1, true, None);
        assert_eq!(preview.gross_asset_sats, 3);
        assert_eq!(preview.protocol_output_sats, 1);
        assert_eq!(preview.recoverable_sats, 2);
    }

    #[test]
    fn one_item_burn_costs_more_pay_than_it_recovers() {
        let preview = estimate_burn_economics(1, 0, true, None);
        assert_eq!(preview.recoverable_sats, 1);
        assert!(preview.recoverable_sats < preview.estimated_fee_sats);
    }

    #[test]
    fn large_inventory_groups_and_hits_cross_mount_cache() {
        let tmp = std::env::temp_dir().join(format!(
            "hc-collectables-perf-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        let services = AppServices::open_in(tmp.clone(), false).expect("open test services");
        let mut items = Vec::with_capacity(200);
        let mut meta = std::collections::HashMap::new();
        let mut art = std::collections::HashMap::new();
        for i in 0..200usize {
            let outpoint = format!("{:064x}.0", i + 1);
            let shelf_id = i % 40;
            items.push(ItemCardRow {
                outpoint: outpoint.clone(),
                origin_outpoint: outpoint.clone(),
                basket: "1sat".to_string(),
                name: format!("Item #{i}"),
                mime: "image/png".to_string(),
                authenticity_status: "brc150".to_string(),
                authenticity_reason: None,
                verified_at_ms: Some(0),
                issuer_key: None,
                art_blob_hash: None,
                sort_key: i as i64,
            });
            meta.insert(
                outpoint.clone(),
                crate::state::ItemDisplayMeta {
                    app: Some(format!("Studio {shelf_id:02}")),
                    ..Default::default()
                },
            );
            art.insert(
                outpoint,
                Arc::from("data:image/png;base64,iVBORw0KGgo="),
            );
        }
        let mut snap = WalletSnapshot::default();
        snap.items = Arc::new(items);
        snap.item_meta = Arc::new(meta);
        snap.item_art = Arc::new(art);

        assert!(lookup_global_group_cache(&snap, "main", "").is_none());
        let grouped = compute_grouped_inventory(&snap, &services, "main", "");
        assert_eq!(grouped.shelves.len(), 40);
        assert!(grouped.ungrouped.is_empty());
        store_global_group_cache(&snap, "main".into(), String::new(), Arc::clone(&grouped));
        let hit = lookup_global_group_cache(&snap, "main", "").expect("global cache hit");
        assert!(Arc::ptr_eq(&grouped, &hit));
        assert!(lookup_global_group_cache(&snap, "main", "Item").is_none());

        // IssuerDisplayContext matches resolve_issuer_display for both attested and unattested keys.
        let mut ctx = services.issuer_display_context("main");
        let key = "02".to_string() + &"ab".repeat(32);
        assert_eq!(
            ctx.resolve(&key, None, false),
            services.resolve_issuer_display("main", &key, None, false)
        );
        assert_eq!(
            ctx.resolve(&key, None, true),
            services.resolve_issuer_display("main", &key, None, true)
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn identity_card_bap_and_presented_key_do_not_false_trigger_shared_name() {
        use base64::Engine as _;
        use handcash_bitcoin::beef::Beef;
        use handcash_bitcoin::tx::{Transaction, TxInput, TxOutput};
        use handcash_primitives::keys::{bap_id_for_address, sign_bsm, SecretKeyBytes};

        let tmp = std::env::temp_dir().join(format!(
            "hc-issuer-card-shared-name-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        let services = AppServices::open_in(tmp.clone(), false).expect("open test services");

        // Build a valid signed BAP ALIAS package for "Kindred Social" with no on-chain LINK to wallet_key.
        let bap_sk = SecretKeyBytes::from_hex(&"22".repeat(32)).unwrap();
        let bap_addr = bap_sk.p2pkh_address(false).unwrap();
        let bap_id = bap_id_for_address(&bap_addr);
        let alias_json = r#"{"name":"Kindred Social","description":"A new kind of social network."}"#;

        fn push_data(script: &mut Vec<u8>, data: &[u8]) {
            if data.len() <= 75 {
                script.push(data.len() as u8);
            } else if data.len() <= 255 {
                script.push(0x4c);
                script.push(data.len() as u8);
            } else {
                script.push(0x4d);
                script.extend_from_slice(&(data.len() as u16).to_le_bytes());
            }
            script.extend_from_slice(data);
        }

        let bap_prefix = b"1BAPSuaPnfGnSBM3GLV9yhxUdYe4vGbdMT";
        let aip_prefix = b"15PciHG22SNLQJXMoSUaWVi7WSqc7hCfva";
        let mut script = vec![0x6a]; // OP_RETURN
        let parts: [&[u8]; 5] = [bap_prefix, b"ALIAS", bap_id.as_bytes(), alias_json.as_bytes(), b"|"];
        let mut aip_msg = vec![0x6a];
        for p in &parts {
            push_data(&mut script, p);
            aip_msg.extend_from_slice(p);
        }
        let sig = sign_bsm(&bap_sk, &aip_msg).unwrap();
        push_data(&mut script, aip_prefix);
        push_data(&mut script, b"BITCOIN_ECDSA");
        push_data(&mut script, bap_addr.as_bytes());
        push_data(&mut script, &sig);

        let tx = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: "aa".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![],
                sequence: u32::MAX,
            }],
            outputs: vec![TxOutput {
                satoshis: 0,
                locking_script: script,
            }],
            lock_time: 0,
        };
        let mut beef = Beef::default();
        beef.merge_raw_tx(&tx.to_bytes().unwrap()).unwrap();
        let beef_b64 = base64::engine::general_purpose::STANDARD.encode(beef.to_bytes().unwrap());

        let wallet_key = "03".to_string() + &"ee".repeat(32);
        let presented_key = "02".to_string() + &"5c".repeat(32);
        let wallet_key_2 = "03".to_string() + &"11".repeat(32);

        // Persist the BAP package, one identity profile for presented_key, and identityCards links.
        services.durable.set(
            "handcash.issuerIdentities.v1:main",
            &serde_json::json!({
                "version": 1,
                "entries": [{ "bapId": bap_id, "storedAt": 1 }]
            })
            .to_string(),
            false,
        );
        services.durable.set(
            &format!("handcash.issuerIdentities.v1:main:{bap_id}"),
            &serde_json::json!({ "v": 1, "bapId": bap_id, "beefB64": beef_b64 }).to_string(),
            false,
        );
        services.durable.set(
            "handcash.identityProfiles.v1:main",
            &serde_json::json!({
                "version": 1,
                "entries": [{ "identityKey": presented_key, "storedAt": 1 }]
            })
            .to_string(),
            false,
        );
        services.durable.set(
            &format!("handcash.identityProfiles.v1:main:{presented_key}"),
            &serde_json::json!({ "name": "Solo Studio", "description": "" }).to_string(),
            false,
        );
        services.durable.set(
            "handcash.identityCards.v1:main",
            &serde_json::json!({
                "version": 1,
                "links": {
                    wallet_key.clone(): { "bapId": bap_id, "issuedAt": "2026-11-07T15:27:53.230Z", "receivedAt": 1 },
                    wallet_key_2.clone(): { "key": presented_key, "issuedAt": "2026-11-07T15:27:53.230Z", "receivedAt": 1 }
                }
            })
            .to_string(),
            false,
        );

        // 1. Single BAP identity via identityCards.v1 must resolve as verified with its BAP ID (not shared-name against itself).
        let resolved_bap = services.resolve_issuer_display("main", &wallet_key, None, true);
        assert_eq!(resolved_bap.label, "Kindred Social");
        assert_eq!(resolved_bap.state, "verified");
        assert_eq!(resolved_bap.profile_id.as_deref(), Some(bap_id.as_str()));

        // 2. Single presented-key identity via identityCards.v1 must also resolve as verified (not shared-name against itself).
        let resolved_presented = services.resolve_issuer_display("main", &wallet_key_2, None, true);
        assert_eq!(resolved_presented.label, "Solo Studio");
        assert_eq!(resolved_presented.state, "verified");
        assert_eq!(
            resolved_presented.profile_id.as_deref(),
            Some(presented_key.as_str())
        );

        // 3. Adding a genuinely distinct profile with the same name must still trigger shared-name.
        let imposter_key = "02".to_string() + &"99".repeat(32);
        services.durable.set(
            "handcash.identityProfiles.v1:main",
            &serde_json::json!({
                "version": 1,
                "entries": [
                    { "identityKey": presented_key, "storedAt": 1 },
                    { "identityKey": imposter_key, "storedAt": 2 }
                ]
            })
            .to_string(),
            false,
        );
        services.durable.set(
            &format!("handcash.identityProfiles.v1:main:{imposter_key}"),
            &serde_json::json!({ "name": "Kindred Social", "description": "" }).to_string(),
            false,
        );
        let duplicate = services.resolve_issuer_display("main", &wallet_key, None, true);
        assert_eq!(duplicate.label, "Kindred Social");
        assert_eq!(duplicate.state, "shared-name");
        assert_eq!(duplicate.profile_id.as_deref(), Some(bap_id.as_str()));

        // 4. Core identity key takes precedence over a linked BAP attestation, and an own
        //    publicIdentities.v1 issuing sub-key resolves to its linked core identity profile.
        let core_owner = "02".to_string() + &"aa".repeat(32);
        let sub_signing_key = "02".to_string() + &"89".repeat(32);
        services.durable.set(
            &format!("handcash.identityProfiles.v1:main:{core_owner}"),
            &serde_json::json!({ "name": "Core Studio", "description": "" }).to_string(),
            false,
        );
        services.durable.set(
            &format!("handcash.identityCards.v1:main"),
            &serde_json::json!({
                "version": 1,
                "links": {
                    wallet_key.clone(): { "bapId": bap_id, "issuedAt": "2026-11-07T15:27:53.230Z", "receivedAt": 1 },
                    wallet_key_2.clone(): { "key": presented_key, "issuedAt": "2026-11-07T15:27:53.230Z", "receivedAt": 1 },
                    sub_signing_key.clone(): { "key": core_owner, "issuedAt": "2026-11-07T15:27:53.230Z", "receivedAt": 1 }
                }
            })
            .to_string(),
            false,
        );
        let core_resolved = services.resolve_issuer_display("main", &sub_signing_key, None, true);
        assert_eq!(core_resolved.label, "Core Studio");
        assert_eq!(core_resolved.identity_key, core_owner);
        assert_eq!(core_resolved.profile_id.as_deref(), Some(core_owner.as_str()));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn handcash_root_issuer_resolves_without_local_profile_only_when_attested() {
        let tmp = std::env::temp_dir().join(format!(
            "hc-root-issuer-display-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        let services = AppServices::open_in(tmp.clone(), false).expect("open test services");
        let root = handcash_bitcoin::issuer::HANDCASH_VERIFIED_ISSUERS_CERTIFIER;

        let attested = services.resolve_issuer_display("main", root, None, true);
        assert_eq!(attested.label, "HandCash");
        assert_eq!(attested.state, "listed");
        assert_eq!(attested.profile_id.as_deref(), Some(root));
        assert!(attested.issuer_attested);

        let unattested = services.resolve_issuer_display("main", root, None, false);
        assert_eq!(unattested.state, "claim");
        assert_eq!(unattested.profile_id, None);
        assert!(!unattested.issuer_attested);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[cfg(feature = "aeon")]
    #[test]
    fn burn_asset_panel_confirm_cta_enabled_and_no_text_overlap() {
        use crate::ui::chrome::WalletActionBarFooter;
        use aeon_native::{layout::LayoutEngine, mutations::TreeMutationWriter, tree::AeonTree};

        let tmp = std::env::temp_dir().join(format!(
            "hc-burn-panel-layout-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        let services = AppServices::open_in(tmp.clone(), false).expect("open test services");

        #[component]
        fn BurnConfirmScene() -> Element {
            let nav_child = use_hook(|| Signal::new(None::<NavChild>));
            let dock_spec = use_hook(|| Signal::new(None::<DockSpec>));
            let mut dock_trigger = use_hook(|| Signal::new(DockTrigger::default()));
            let toast = use_hook(|| Signal::new(None::<ToastNotice>));
            let mut pass = use_hook(|| Signal::new(0u8));

            let mut items = Vec::with_capacity(54);
            let mut outpoints = Vec::with_capacity(54);
            let issuer_key = format!("02{}", "11".repeat(32));
            for i in 0..54usize {
                let op = format!("{:064x}.0", i + 1);
                outpoints.push(op.clone());
                items.push(ItemCardRow {
                    outpoint: op.clone(),
                    origin_outpoint: op,
                    basket: "1sat".into(),
                    name: format!("Collectable #{i}"),
                    mime: "image/png".into(),
                    authenticity_status: "brc150".into(),
                    authenticity_reason: None,
                    verified_at_ms: Some(0),
                    issuer_key: Some(issuer_key.clone()),
                    art_blob_hash: None,
                    sort_key: i as i64,
                });
            }
            let mut snap = WalletSnapshot::default();
            snap.items = Arc::new(items);

            let p = *pass.read();
            if p == 0 {
                pass.set(1);
            } else if p == 1 {
                pass.set(2);
                dock_trigger.set(DockTrigger { seq: 1, action_id: "review" });
            }

            let css = &*crate::css_scope::SCOPED_SHEETS;
            let theme = crate::theme::build_theme_override_css(&crate::theme::ResolvedTheme::dark_handcash());
            let spec_now = dock_spec.read().clone();
            rsx! {
                style { "{css}" }
                style { "{theme}" }
                div { class: "hc-root", "data-hc": "", "data-aeon-mode": "dark", style: "width: 760px; height: 640px; display: flex; flex-direction: column;",
                    if let Some(spec) = spec_now {
                        WalletActionBarFooter { spec, trigger: dock_trigger }
                    }
                    BurnAssetPanel {
                        outpoints,
                        chain: "main".to_string(),
                        snap,
                        nav_child,
                        dock_spec,
                        dock_trigger,
                        toast,
                    }
                }
            }
        }

        let mut dom = VirtualDom::new(BurnConfirmScene);
        dom.provide_root_context(Arc::clone(&services));
        let mut tree = AeonTree::new();
        dom.rebuild(&mut TreeMutationWriter::new(&mut tree));
        for _ in 0..4 {
            dom.render_immediate(&mut TreeMutationWriter::new(&mut tree));
        }

        // Confirm CTA dock must be enabled and carry danger CTA highlight.
        let confirm_btn = tree.nodes.iter().flatten().find(|n| {
            n.attr("aria-label") == Some("Confirm burn")
        }).expect("Confirm burn CTA button must render");
        assert!(
            confirm_btn.attr("disabled").is_none(),
            "Confirm burn CTA must be enabled and selectable"
        );
        let footer = tree.nodes.iter().flatten().find(|n| {
            n.attr("class").is_some_and(|c| c.contains("wallet-action-bar--nav"))
        }).expect("action bar footer must render");
        assert_eq!(footer.attr("data-cta"), Some("danger"), "Confirm burn dock must highlight danger CTA");

        let tokens = aeon_native::theme::tokens_for(aeon_native::AeonTheme::Emerald, aeon_native::AeonMode::Dark);
        let mut engine = LayoutEngine::new();
        let layout = engine.compute(&tree.nodes, tree.root, 760.0, 640.0, &tokens);
        let rect_of = |cls: &str| {
            tree.nodes.iter().flatten()
                .find(|n| n.attr("class").is_some_and(|c| c.split_ascii_whitespace().any(|t| t == cls)))
                .and_then(|n| layout.get(n.id).map(|l| l.abs_rect))
                .unwrap_or_else(|| panic!("missing node with class `{cls}`"))
        };
        let eyebrow = rect_of("burn-eyebrow");
        let name = rect_of("collectable-details-name");
        let issuers = rect_of("asset-issuers");
        let confirm_to = rect_of("send-confirm-to");
        let breakdown = rect_of("burn-breakdown");
        let note = rect_of("burn-note");
        let media = rect_of("burn-hero-media");
        let media_id = tree.nodes.iter().flatten()
            .find(|n| n.attr("class").is_some_and(|c| c.split_ascii_whitespace().any(|t| t == "burn-hero-media")))
            .unwrap().id;
        let mut media_max_right = media.x + media.width;
        for n in tree.nodes.iter().flatten() {
            if n.id == media_id || tree.ancestors(n.id).contains(&media_id) {
                if let Some(l) = layout.get(n.id) {
                    if l.abs_rect.width > 1.0 && l.abs_rect.height > 1.0 {
                        media_max_right = media_max_right.max(l.abs_rect.x + l.abs_rect.width);
                    }
                }
            }
        }
        assert!(media_max_right <= eyebrow.x + 0.5, "burn facepile overlaps eyebrow: media_right={media_max_right} vs {eyebrow:?}");
        assert!(media_max_right <= name.x + 0.5, "burn facepile overlaps name: media_right={media_max_right} vs {name:?}");
        assert!(media_max_right <= issuers.x + 0.5, "burn facepile overlaps issuers: media_right={media_max_right} vs {issuers:?}");
        assert!(eyebrow.y + eyebrow.height <= name.y + 0.5, "eyebrow overlaps name: {eyebrow:?} vs {name:?}");
        assert!(name.y + name.height <= issuers.y + 0.5, "name overlaps issuers: {name:?} vs {issuers:?}");
        assert!(issuers.y + issuers.height <= confirm_to.y + 0.5, "issuers overlaps confirm-to: {issuers:?} vs {confirm_to:?}");
        assert!(confirm_to.y + confirm_to.height <= breakdown.y + 0.5, "confirm-to overlaps breakdown: {confirm_to:?} vs {breakdown:?}");
        assert!(breakdown.y + breakdown.height <= note.y + 0.5, "breakdown overlaps note: {breakdown:?} vs {note:?}");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[cfg(feature = "aeon")]
    #[test]
    fn burn_and_toast_bounds_matrix_lower_and_upper_no_overlap_or_clip() {
        use aeon_native::{layout::LayoutEngine, mutations::TreeMutationWriter, tree::AeonTree};

        let tmp = std::env::temp_dir().join(format!(
            "hc-burn-bounds-matrix-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        let services = AppServices::open_in(tmp.clone(), false).expect("open test services");

        let svg_bytes = b"<svg xmlns='http://www.w3.org/2000/svg' width='128' height='128'><rect width='128' height='128' fill='#38cb7b'/></svg>";
        let art_svg = format!(
            "data:image/svg+xml;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(svg_bytes)
        );

        let cases: &[(usize, &str, bool, usize, f32)] = &[
            (1, "X", false, 0, 760.0),
            (1, "Ultra-Rare Limited Edition Genesis Collectible Series Alpha Edition #00001", true, 1, 760.0),
            (1, "Ultra-Rare Limited Edition Genesis Collectible Series Alpha Edition #00001", true, 1, 380.0),
            (2, "Pair Item", true, 2, 760.0),
            (3, "Trio Item", true, 3, 380.0),
            (54, "SigmaSkins Genesis Collector Item", true, 5, 760.0),
            (54, "SigmaSkins Genesis Collector Item", true, 5, 380.0),
        ];

        for &(count, base_name, with_art, issuer_count, viewport_w) in cases {
            for confirm_step in [false, true] {
                #[derive(Clone, PartialEq)]
                struct CaseProps {
                    count: usize,
                    base_name: String,
                    art: Option<String>,
                    issuer_count: usize,
                    confirm_step: bool,
                    viewport_w: f32,
                }

                #[component]
                fn MatrixBurnScene(props: CaseProps) -> Element {
                    let nav_child = use_hook(|| Signal::new(None::<NavChild>));
                    let dock_spec = use_hook(|| Signal::new(None::<DockSpec>));
                    let mut dock_trigger = use_hook(|| Signal::new(DockTrigger::default()));
                    let toast = use_hook(|| Signal::new(None::<ToastNotice>));
                    let mut pass = use_hook(|| Signal::new(0u8));

                    let mut items = Vec::with_capacity(props.count);
                    let mut outpoints = Vec::with_capacity(props.count);
                    let mut art_map = std::collections::HashMap::new();
                    for i in 0..props.count {
                        let op = format!("{:064x}.0", i + 1);
                        outpoints.push(op.clone());
                        let issuer_key = if props.issuer_count > 0 {
                            Some(format!("02{:02x}{}", (i % props.issuer_count) + 1, "aa".repeat(31)))
                        } else {
                            None
                        };
                        if let Some(ref a) = props.art {
                            art_map.insert(op.clone(), Arc::from(a.as_str()));
                        }
                        items.push(ItemCardRow {
                            outpoint: op.clone(),
                            origin_outpoint: op,
                            basket: "1sat".into(),
                            name: if props.count == 1 { props.base_name.clone() } else { format!("{} #{i}", props.base_name) },
                            mime: "image/png".into(),
                            authenticity_status: "brc150".into(),
                            authenticity_reason: None,
                            verified_at_ms: Some(0),
                            issuer_key,
                            art_blob_hash: None,
                            sort_key: i as i64,
                        });
                    }
                    let mut snap = WalletSnapshot::default();
                    snap.items = Arc::new(items);
                    snap.item_art = Arc::new(art_map);

                    if props.confirm_step {
                        let p = *pass.read();
                        if p == 0 {
                            pass.set(1);
                        } else if p == 1 {
                            pass.set(2);
                            dock_trigger.set(DockTrigger { seq: 1, action_id: "review" });
                        }
                    }

                    let css = &*crate::css_scope::SCOPED_SHEETS;
                    let theme = crate::theme::build_theme_override_css(&crate::theme::ResolvedTheme::dark_handcash());
                    let root_style = format!("width: {}px; height: 640px; display: flex; flex-direction: column;", props.viewport_w);
                    rsx! {
                        style { "{css}" }
                        style { "{theme}" }
                        div { class: "hc-root", "data-hc": "", "data-aeon-mode": "dark", style: "{root_style}",
                            BurnAssetPanel {
                                outpoints,
                                chain: "main".to_string(),
                                snap,
                                nav_child,
                                dock_spec,
                                dock_trigger,
                                toast,
                            }
                        }
                    }
                }

                let props = CaseProps {
                    count,
                    base_name: base_name.to_string(),
                    art: with_art.then(|| art_svg.clone()),
                    issuer_count,
                    confirm_step,
                    viewport_w,
                };
                let mut dom = VirtualDom::new_with_props(MatrixBurnScene, props);
                dom.provide_root_context(Arc::clone(&services));
                let mut tree = AeonTree::new();
                dom.rebuild(&mut TreeMutationWriter::new(&mut tree));
                for _ in 0..4 {
                    dom.render_immediate(&mut TreeMutationWriter::new(&mut tree));
                }
                let tokens = aeon_native::theme::tokens_for(aeon_native::AeonTheme::Emerald, aeon_native::AeonMode::Dark);
                let mut engine = LayoutEngine::new();
                let layout = engine.compute(&tree.nodes, tree.root, viewport_w, 640.0, &tokens);

                let media_id = tree.nodes.iter().flatten()
                    .find(|n| n.attr("class").is_some_and(|c| c.split_ascii_whitespace().any(|t| t == "burn-hero-media")))
                    .expect("burn-hero-media must render").id;
                let mut media_right = layout.get(media_id).unwrap().abs_rect.x + layout.get(media_id).unwrap().abs_rect.width;
                for n in tree.nodes.iter().flatten() {
                    if n.id == media_id || tree.ancestors(n.id).contains(&media_id) {
                        if let Some(l) = layout.get(n.id) {
                            if l.abs_rect.width > 1.0 && l.abs_rect.height > 1.0 {
                                media_right = media_right.max(l.abs_rect.x + l.abs_rect.width);
                            }
                        }
                    }
                }
                let eyebrow = tree.nodes.iter().flatten()
                    .find(|n| n.attr("class").is_some_and(|c| c.split_ascii_whitespace().any(|t| t == "burn-eyebrow")))
                    .and_then(|n| layout.get(n.id).map(|l| l.abs_rect))
                    .expect("burn-eyebrow");
                let name_r = tree.nodes.iter().flatten()
                    .find(|n| n.attr("class").is_some_and(|c| c.split_ascii_whitespace().any(|t| t == "collectable-details-name")))
                    .and_then(|n| layout.get(n.id).map(|l| l.abs_rect))
                    .expect("collectable-details-name");
                assert!(
                    media_right <= eyebrow.x + 0.5 && media_right <= name_r.x + 0.5,
                    "case (count={count}, confirm={confirm_step}, w={viewport_w}): facepile right={media_right} overlaps text eyebrow={eyebrow:?} name={name_r:?}"
                );
                assert!(
                    eyebrow.y + eyebrow.height <= name_r.y + 0.5,
                    "case (count={count}, confirm={confirm_step}, w={viewport_w}): eyebrow overlaps name: {eyebrow:?} vs {name_r:?}"
                );
                assert!(
                    name_r.x + name_r.width <= viewport_w + 1.0,
                    "case (count={count}, confirm={confirm_step}, w={viewport_w}): name overflows viewport: {name_r:?}"
                );
            }
        }

        let toast_cases: &[(&str, &str, f32)] = &[
            ("Copied", "1 sat", 406.0),
            ("54 collectables burned", "54 physical sats recovered · f7b58190…48d2d8", 406.0),
            ("54 collectables burned", "54 physical sats recovered · f7b58190…48d2d8", 340.0),
            ("Batch permanent burn completed successfully across 100 items", "Recovered 100 physical satoshis into your Pay wallet after network fees · transaction 0123456789abcdef0123456789abcdef", 340.0),
        ];
        for &(title, body, card_w) in toast_cases {
            #[derive(Clone, PartialEq)]
            struct ToastProps { title: String, body: String, card_w: f32 }
            #[component]
            fn ToastScene(props: ToastProps) -> Element {
                let css = &*crate::css_scope::SCOPED_SHEETS;
                let theme = crate::theme::build_theme_override_css(&crate::theme::ResolvedTheme::dark_handcash());
                let wrap_style = format!("position: relative; width: {}px; height: 260px;", props.card_w);
                rsx! {
                    style { "{css}" }
                    style { "{theme}" }
                    div { class: "hc-root", "data-hc": "", "data-aeon-mode": "dark",
                        div { class: "what-is-bsv", "data-aeon-state": "toast-success", style: "{wrap_style}",
                            button { r#type: "button", class: "bsv-toast-cover", "data-tone": "success",
                                strong { class: "bsv-toast-title", "{props.title}" }
                                span { class: "bsv-toast-body", "{props.body}" }
                            }
                        }
                    }
                }
            }
            let mut dom = VirtualDom::new_with_props(ToastScene, ToastProps { title: title.into(), body: body.into(), card_w });
            let mut tree = AeonTree::new();
            dom.rebuild(&mut TreeMutationWriter::new(&mut tree));
            let tokens = aeon_native::theme::tokens_for(aeon_native::AeonTheme::Emerald, aeon_native::AeonMode::Dark);
            let mut engine = LayoutEngine::new();
            let layout = engine.compute(&tree.nodes, tree.root, card_w, 300.0, &tokens);
            let find_r = |cls: &str| {
                tree.nodes.iter().flatten()
                    .find(|n| n.attr("class").is_some_and(|c| c.split_ascii_whitespace().any(|t| t == cls)))
                    .and_then(|n| layout.get(n.id).map(|l| l.abs_rect))
                    .unwrap_or_else(|| panic!("missing {cls}"))
            };
            let cover = find_r("bsv-toast-cover");
            let t_rect = find_r("bsv-toast-title");
            let b_rect = find_r("bsv-toast-body");
            assert!(t_rect.x >= cover.x - 0.5 && t_rect.x + t_rect.width <= cover.x + cover.width + 0.5,
                "toast title clips outside cover (w={card_w}): title={t_rect:?} cover={cover:?}");
            assert!(b_rect.x >= cover.x - 0.5 && b_rect.x + b_rect.width <= cover.x + cover.width + 0.5,
                "toast body clips outside cover (w={card_w}): body={b_rect:?} cover={cover:?}");
            assert!(t_rect.y + t_rect.height <= b_rect.y + 0.5,
                "toast title overlaps body (w={card_w}): title={t_rect:?} body={b_rect:?}");
        }

        for &(count, viewport_w) in &[(2usize, 760.0f32), (3, 380.0), (54, 760.0), (54, 380.0)] {
            #[derive(Clone, PartialEq)]
            struct SendBatchProps { count: usize, art: String, viewport_w: f32 }
            #[component]
            fn SendBatchScene(props: SendBatchProps) -> Element {
                let nav_child = use_hook(|| Signal::new(None::<NavChild>));
                let dock_spec = use_hook(|| Signal::new(None::<DockSpec>));
                let dock_trigger = use_hook(|| Signal::new(DockTrigger::default()));
                let toast = use_hook(|| Signal::new(None::<ToastNotice>));
                let mut items = Vec::with_capacity(props.count);
                let mut outpoints = Vec::with_capacity(props.count);
                let mut art_map = std::collections::HashMap::new();
                for i in 0..props.count {
                    let op = format!("{:064x}.0", i + 100);
                    outpoints.push(op.clone());
                    art_map.insert(op.clone(), Arc::from(props.art.as_str()));
                    items.push(ItemCardRow {
                        outpoint: op.clone(),
                        origin_outpoint: op,
                        basket: "1sat".into(),
                        name: format!("SigmaSkins Genesis Collector Item #{i}"),
                        mime: "image/png".into(),
                        authenticity_status: "brc150".into(),
                        authenticity_reason: None,
                        verified_at_ms: Some(0),
                        issuer_key: Some(format!("02{:02x}{}", (i % 4) + 1, "bb".repeat(31))),
                        art_blob_hash: None,
                        sort_key: i as i64,
                    });
                }
                let mut snap = WalletSnapshot::default();
                snap.items = Arc::new(items);
                snap.item_art = Arc::new(art_map);
                let css = &*crate::css_scope::SCOPED_SHEETS;
                let theme = crate::theme::build_theme_override_css(&crate::theme::ResolvedTheme::dark_handcash());
                let root_style = format!("width: {}px; height: 640px; display: flex; flex-direction: column;", props.viewport_w);
                rsx! {
                    style { "{css}" }
                    style { "{theme}" }
                    div { class: "hc-root", "data-hc": "", "data-aeon-mode": "dark", style: "{root_style}",
                        SendCollectablePanel {
                            outpoints,
                            chain: "main".to_string(),
                            snap,
                            nav_child,
                            dock_spec,
                            dock_trigger,
                            toast,
                        }
                    }
                }
            }
            let mut dom = VirtualDom::new_with_props(SendBatchScene, SendBatchProps { count, art: art_svg.clone(), viewport_w });
            dom.provide_root_context(Arc::clone(&services));
            let mut tree = AeonTree::new();
            dom.rebuild(&mut TreeMutationWriter::new(&mut tree));
            let tokens = aeon_native::theme::tokens_for(aeon_native::AeonTheme::Emerald, aeon_native::AeonMode::Dark);
            let mut engine = LayoutEngine::new();
            let layout = engine.compute(&tree.nodes, tree.root, viewport_w, 640.0, &tokens);
            let media_id = tree.nodes.iter().flatten()
                .find(|n| n.attr("class").is_some_and(|c| c.split_ascii_whitespace().any(|t| t == "burn-hero-media")))
                .expect("send batch burn-hero-media must render").id;
            let mut media_right = layout.get(media_id).unwrap().abs_rect.x + layout.get(media_id).unwrap().abs_rect.width;
            for n in tree.nodes.iter().flatten() {
                if n.id == media_id || tree.ancestors(n.id).contains(&media_id) {
                    if let Some(l) = layout.get(n.id) {
                        if l.abs_rect.width > 1.0 && l.abs_rect.height > 1.0 {
                            media_right = media_right.max(l.abs_rect.x + l.abs_rect.width);
                        }
                    }
                }
            }
            let name_r = tree.nodes.iter().flatten()
                .find(|n| n.attr("class").is_some_and(|c| c.split_ascii_whitespace().any(|t| t == "collectable-details-name")))
                .and_then(|n| layout.get(n.id).map(|l| l.abs_rect))
                .expect("send batch collectable-details-name");
            assert!(
                media_right <= name_r.x + 0.5,
                "send batch (count={count}, w={viewport_w}): facepile right={media_right} overlaps text name={name_r:?}"
            );
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[cfg(feature = "aeon")]
    #[test]
    fn aeon_meta_dl_mono_does_not_stack_vertically_and_toast_durations_match_ts() {
        use aeon_native::{AeonTree, LayoutEngine, TreeMutationWriter};

        // 1. Toast duration & tone normalization match TS src/wallet/toast.ts
        assert_eq!(ToastNotice { title: "Copied address".into(), body: None, tone: "success" }.duration_ms(), 4_500);
        assert_eq!(ToastNotice { title: "Asset ID copied".into(), body: None, tone: "success" }.duration_ms(), 4_500);
        assert_eq!(ToastNotice { title: "Synced".into(), body: None, tone: "success" }.duration_ms(), 5_500);
        assert_eq!(ToastNotice { title: "Broadcast queued".into(), body: None, tone: "info" }.normalized_tone(), "neutral");
        assert_eq!(ToastNotice { title: "Broadcast queued".into(), body: None, tone: "info" }.duration_ms(), 10_500);
        assert_eq!(ToastNotice { title: "Send failed".into(), body: None, tone: "error" }.duration_ms(), 14_000);

        // 2. dl.collectable-details-meta with span.mono (Basket: bntnft, Collection) never collapses to 1-char vertical column
        #[component]
        fn MetaScene() -> Element {
            let css = &*crate::css_scope::SCOPED_SHEETS;
            let theme = crate::theme::build_theme_override_css(&crate::theme::ResolvedTheme::dark_handcash());
            rsx! {
                style { "{css}" }
                style { "{theme}" }
                div { class: "hc-root", "data-hc": "", "data-aeon-mode": "dark", style: "width: 480px; height: 420px; display: flex; flex-direction: column;",
                    div { class: "nav-child-panel collectable-details",
                        dl { class: "collectable-details-meta",
                            dt { "Basket" }
                            dd { class: "test-dd-basket", span { class: "mono", "bntnft" } }
                            dt { "Collection" }
                            dd { class: "test-dd-col", span { class: "mono", "ddc72a311563e4…7ee290" } }
                        }
                    }
                }
            }
        }
        let mut dom = VirtualDom::new(MetaScene);
        let mut tree = AeonTree::new();
        dom.rebuild(&mut TreeMutationWriter::new(&mut tree));
        let tokens = aeon_native::theme::tokens_for(aeon_native::AeonTheme::Emerald, aeon_native::AeonMode::Dark);
        let mut engine = LayoutEngine::new();
        let layout = engine.compute(&tree.nodes, tree.root, 480.0, 420.0, &tokens);
        for cls in ["test-dd-basket", "test-dd-col"] {
            let r = tree.nodes.iter().flatten()
                .find(|n| n.attr("class").is_some_and(|c| c.split_ascii_whitespace().any(|t| t == cls)))
                .and_then(|n| layout.get(n.id).map(|l| l.abs_rect))
                .unwrap_or_else(|| panic!("missing {cls}"));
            assert!(r.width >= 200.0, "{cls} collapsed horizontally in aeon-native: {r:?}");
            assert!(r.height <= 36.0, "{cls} stacked vertically into needlessly tall box in aeon-native: {r:?}");
        }
    }

    #[cfg(feature = "aeon")]
    #[test]
    fn send_collectable_confirm_button_is_enabled_and_wired() {
        let tmp = std::env::temp_dir().join(format!(
            "hc-send-collect-confirm-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        let services = AppServices::open_in(tmp.clone(), false).expect("open services");
        let _ = services.create_vault("alice", "TestPass123!", "main").expect("create vault");

        let op = format!("{}.0", "aa".repeat(32));
        let mut snap = WalletSnapshot::default();
        snap.items = Arc::new(vec![ItemCardRow {
            outpoint: op.clone(),
            origin_outpoint: op.clone(),
            basket: "1sat".into(),
            name: "Alpha Sword".into(),
            mime: "image/png".into(),
            authenticity_status: "brc150".into(),
            authenticity_reason: None,
            verified_at_ms: Some(1),
            issuer_key: None,
            art_blob_hash: None,
            sort_key: 1,
        }]);

        let observed_dock: Arc<std::sync::Mutex<Option<DockSpec>>> = Arc::new(std::sync::Mutex::new(None));
        let trigger_slot: Arc<std::sync::Mutex<Option<Signal<DockTrigger>>>> = Arc::new(std::sync::Mutex::new(None));

        #[derive(Clone)]
        struct SendFlowProps {
            op: String,
            snap: WalletSnapshot,
            observed_dock: Arc<std::sync::Mutex<Option<DockSpec>>>,
            trigger_slot: Arc<std::sync::Mutex<Option<Signal<DockTrigger>>>>,
        }
        impl PartialEq for SendFlowProps {
            fn eq(&self, other: &Self) -> bool {
                self.op == other.op
            }
        }

        #[component]
        fn SendFlowScene(props: SendFlowProps) -> Element {
            let nav_child = use_hook(|| Signal::new(Some(NavChild::SendCollectable(props.op.clone()))));
            let dock_spec = use_hook(|| Signal::new(None::<DockSpec>));
            let dock_trigger = use_hook(|| Signal::new(DockTrigger::default()));
            let toast = use_hook(|| Signal::new(None::<ToastNotice>));
            *props.trigger_slot.lock().unwrap() = Some(dock_trigger);
            *props.observed_dock.lock().unwrap() = dock_spec.read().clone();
            rsx! {
                SendCollectablePanel {
                    outpoints: vec![props.op.clone()],
                    chain: "main".to_string(),
                    snap: props.snap.clone(),
                    nav_child,
                    dock_spec,
                    dock_trigger,
                    toast,
                }
            }
        }

        let dom = VirtualDom::new_with_props(
            SendFlowScene,
            SendFlowProps {
                op: op.clone(),
                snap: snap.clone(),
                observed_dock: Arc::clone(&observed_dock),
                trigger_slot: Arc::clone(&trigger_slot),
            },
        );
        dom.provide_root_context(Arc::clone(&services));
        let mut session = aeon_native::AeonNativeSession::from_virtual_dom(dom, 900.0, 640.0);
        let settle = |s: &mut aeon_native::AeonNativeSession| {
            for _ in 0..4 {
                s.sync();
            }
        };
        settle(&mut session);
        // 1. Editing state: Review is disabled until a valid recipient is entered.
        let d0 = observed_dock.lock().unwrap().clone().expect("dock spec");
        assert_eq!(d0.primary.id, "review");
        assert!(d0.primary.disabled);

        // Type a valid BSV address into #collectable-to.
        let input_id = session
            .tree
            .nodes
            .iter()
            .flatten()
            .find(|n| n.attr("id") == Some("collectable-to"))
            .expect("collectable-to input")
            .id;
        session.tree.set_focus(Some(input_id));
        session.dispatch_key_down(
            dioxus::html::Key::Character("1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa".into()),
            dioxus::html::Code::Unidentified,
            Some("1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa"),
            false,
        );
        settle(&mut session);
        let d1 = observed_dock.lock().unwrap().clone().expect("dock spec");
        assert_eq!(d1.primary.id, "review");
        assert!(!d1.primary.disabled, "Review must enable once recipient is valid");

        // 2. Click Review -> Confirm page must have an ENABLED Confirm button and Back button.
        {
            let mut trig = trigger_slot.lock().unwrap().unwrap();
            trig.set(DockTrigger { seq: 1, action_id: "review" });
        }
        settle(&mut session);
        let d2 = observed_dock.lock().unwrap().clone().expect("dock spec");
        assert_eq!(d2.primary.id, "confirm");
        assert!(!d2.primary.disabled, "Confirm button must NOT be disabled on confirm screen");
        assert_eq!(d2.secondary.as_ref().map(|s| s.id), Some("back"));

        // 3. Back returns to Editing with Review still enabled (recipient preserved).
        {
            let mut trig = trigger_slot.lock().unwrap().unwrap();
            trig.set(DockTrigger { seq: 2, action_id: "back" });
        }
        settle(&mut session);
        let d3 = observed_dock.lock().unwrap().clone().expect("dock spec");
        assert_eq!(d3.primary.id, "review");
        assert!(!d3.primary.disabled);

        // 4. Review -> Confirm dispatches transfer_collectables_async (never stuck!).
        {
            let mut trig = trigger_slot.lock().unwrap().unwrap();
            trig.set(DockTrigger { seq: 3, action_id: "review" });
        }
        settle(&mut session);
        {
            let mut trig = trigger_slot.lock().unwrap().unwrap();
            trig.set(DockTrigger { seq: 4, action_id: "confirm" });
        }
        for _ in 0..40 {
            settle(&mut session);
            if observed_dock
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|d| d.aria_label == "Collectable send failure actions")
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        let d4 = observed_dock.lock().unwrap().clone().expect("dock spec");
        assert_eq!(d4.aria_label, "Collectable send failure actions");
        assert_eq!(d4.primary.id, "back");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn empty_unscanned_items_are_hidden_and_counted_as_pending() {
        let tmp = std::env::temp_dir().join(format!(
            "hc-pending-scan-count-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        let services = AppServices::open_in(tmp.clone(), false).expect("open services");

        let ready_op = format!("{}.0", "11".repeat(32));
        let empty_1 = format!("{}.0", "22".repeat(32));
        let empty_2 = format!("{}.0", "33".repeat(32));
        let mut snap = WalletSnapshot::default();
        snap.items_total = 10;
        snap.items = Arc::new(vec![
            ItemCardRow {
                outpoint: ready_op.clone(),
                origin_outpoint: ready_op.clone(),
                basket: "1sat".into(),
                name: "Dragon Shield".into(),
                mime: "image/png".into(),
                authenticity_status: "proven_brc150".into(),
                authenticity_reason: None,
                verified_at_ms: Some(1),
                issuer_key: None,
                art_blob_hash: None,
                sort_key: 3,
            },
            ItemCardRow {
                outpoint: empty_1.clone(),
                origin_outpoint: empty_1,
                basket: "1sat".into(),
                name: String::new(),
                mime: String::new(),
                authenticity_status: "unproven".into(),
                authenticity_reason: None,
                verified_at_ms: None,
                issuer_key: None,
                art_blob_hash: None,
                sort_key: 2,
            },
            ItemCardRow {
                outpoint: empty_2.clone(),
                origin_outpoint: empty_2,
                basket: "1sat".into(),
                name: String::new(),
                mime: String::new(),
                authenticity_status: "unproven".into(),
                authenticity_reason: None,
                verified_at_ms: None,
                issuer_key: None,
                art_blob_hash: None,
                sort_key: 1,
            },
        ]);

        let grouped = compute_grouped_inventory(&snap, &services, "main", "");
        assert_eq!(grouped.visible_outpoints, vec![ready_op]);
        assert_eq!(grouped.pending_scan_count, 9);
        assert!(!grouped.filtered_empty);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn attempted_unproven_empty_items_do_not_stay_pending_scan() {
        let tmp = std::env::temp_dir().join(format!(
            "hc-attempted-pending-scan-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        let services = AppServices::open_in(tmp.clone(), false).expect("open services");

        let proven_1 = format!("{}.0", "11".repeat(32));
        let proven_2 = format!("{}.0", "22".repeat(32));
        let attempted_1 = format!("{}.0", "33".repeat(32));
        let attempted_2 = format!("{}.0", "44".repeat(32));
        let mut snap = WalletSnapshot::default();
        snap.items_total = 4;
        snap.items = Arc::new(vec![
            ItemCardRow {
                outpoint: proven_1.clone(),
                origin_outpoint: proven_1.clone(),
                basket: "1sat".into(),
                name: "HandCash Item 1".into(),
                mime: "image/png".into(),
                authenticity_status: "proven_brc150".into(),
                authenticity_reason: None,
                verified_at_ms: Some(1),
                issuer_key: None,
                art_blob_hash: None,
                sort_key: 4,
            },
            ItemCardRow {
                outpoint: proven_2.clone(),
                origin_outpoint: proven_2.clone(),
                basket: "1sat".into(),
                name: "HandCash Item 2".into(),
                mime: "image/png".into(),
                authenticity_status: "proven_brc150".into(),
                authenticity_reason: None,
                verified_at_ms: Some(2),
                issuer_key: None,
                art_blob_hash: None,
                sort_key: 3,
            },
            ItemCardRow {
                outpoint: attempted_1.clone(),
                origin_outpoint: attempted_1,
                basket: "1sat".into(),
                name: String::new(),
                mime: String::new(),
                authenticity_status: "unproven".into(),
                authenticity_reason: Some("origin output has no ord envelope".into()),
                verified_at_ms: None,
                issuer_key: None,
                art_blob_hash: None,
                sort_key: 2,
            },
            ItemCardRow {
                outpoint: attempted_2.clone(),
                origin_outpoint: attempted_2,
                basket: "1sat".into(),
                name: String::new(),
                mime: String::new(),
                authenticity_status: "invalid".into(),
                authenticity_reason: None,
                verified_at_ms: None,
                issuer_key: None,
                art_blob_hash: None,
                sort_key: 1,
            },
        ]);

        let grouped = compute_grouped_inventory(&snap, &services, "main", "");
        assert_eq!(grouped.visible_outpoints, vec![proven_1, proven_2]);
        assert_eq!(grouped.pending_scan_count, 0);
        assert!(!grouped.filtered_empty);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
