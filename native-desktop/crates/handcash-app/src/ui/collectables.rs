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
    CheckIcon, CollectablesIcon, ExpandMoreIcon, FireIcon, SendIcon, VerifiedIcon, ViewGridIcon,
    ViewListIcon, WarningIcon,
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
use aeon_dioxus::use_aeon_machine;
use base64::Engine as _;
use dioxus::prelude::*;
use handcash_machines::asset_burn_ui::{
    AssetBurnUiEvent, AssetBurnUiMachine, AssetBurnUiState,
};
use handcash_machines::asset_send::{AssetSendEvent, AssetSendMachine, AssetSendState};
use handcash_storage::ItemCardRow;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// Strictly follows AGENTS.md authenticity order:
/// only complete BRC-150 proofs display as verified; indexer/marker claims stay `unproven`.
pub fn authenticity_display(status: &str) -> (&'static str, &'static str) {
    match status.trim().to_ascii_lowercase().as_str() {
        "brc150" | "proven_brc150" | "brc156" => ("Verified · BRC-150", "brc150"),
        "verifying" | "pending" => ("Verifying…", "verifying"),
        "invalid" => ("Cannot be verified", "unproven"),
        _ => ("Unverified identity", "unproven"),
    }
}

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
                onclick: move |_| {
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
                onclick: move |_| {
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
            aria_label: "Verified BRC-150",
            title: "Verified · BRC-150",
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

impl IssuerView {
    /// TS `issuerTrustNote` + `issuerViewTitle`.
    fn title(&self) -> String {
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
fn CollectSelect(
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
            onclick: move |evt| {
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
/// Stores `usize` indices into `snap.items` so the grouped model can be memoized across UI renders.
struct IdentityShelf {
    key: String,
    collections: Vec<(String, String, Vec<usize>)>,
    loose: Vec<usize>,
    faces: FacepileList,
    fingerprint_id: Option<String>,
    avatar_url: Option<SharedArtworkSrc>,
    label: String,
    /// TS `issuerViewState` for the trust badge.
    trust_state: &'static str,
    /// Hover title on the shelf name.
    title: String,
    items: Arc<Vec<usize>>,
    quantity_label: String,
}

/// Cached grouped inventory shared across tab switches and background computation.
struct GroupedInventory {
    filtered_empty: bool,
    visible_indices: Vec<usize>,
    shelves: Vec<IdentityShelf>,
    ungrouped: Vec<usize>,
}

struct GlobalGroupCacheEntry {
    items_arc: Arc<Vec<ItemCardRow>>,
    meta_arc: Arc<std::collections::HashMap<String, crate::state::ItemDisplayMeta>>,
    art_arc: Arc<std::collections::HashMap<String, String>>,
    chain: String,
    query: String,
    grouped: Arc<GroupedInventory>,
}

impl GlobalGroupCacheEntry {
    fn matches(&self, snap: &WalletSnapshot, chain: &str, query: &str) -> bool {
        Arc::ptr_eq(&self.items_arc, &snap.items)
            && Arc::ptr_eq(&self.meta_arc, &snap.item_meta)
            && Arc::ptr_eq(&self.art_arc, &snap.item_art)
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
    let guard = lock.lock().ok()?;
    guard
        .as_ref()
        .filter(|e| e.matches(snap, chain, query))
        .map(|e| Arc::clone(&e.grouped))
}

fn store_global_group_cache(
    snap: &WalletSnapshot,
    chain: String,
    query: String,
    grouped: Arc<GroupedInventory>,
) {
    let lock = GLOBAL_GROUP_CACHE.get_or_init(|| std::sync::Mutex::new(None));
    if let Ok(mut guard) = lock.lock() {
        *guard = Some(GlobalGroupCacheEntry {
            items_arc: Arc::clone(&snap.items),
            meta_arc: Arc::clone(&snap.item_meta),
            art_arc: Arc::clone(&snap.item_art),
            chain,
            query,
            grouped,
        });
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
fn group_by_identity(
    indices: &[usize],
    snap: &WalletSnapshot,
    services: &AppServices,
    chain: &str,
) -> (Vec<IdentityShelf>, Vec<usize>) {
    use handcash_engine::collectables::{self, Attribution};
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
    let model = collectables::group(&projected, &[]);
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
            let shelf_items: Vec<usize> = s
                .items
                .iter()
                .filter_map(|op| by_outpoint.get(op.as_str()).copied())
                .collect();
            let proven_count = shelf_items
                .iter()
                .filter(|&&idx| authenticity_display(&snap.items[idx].authenticity_status).1 == "brc150")
                .count();
            let quantity_label = handcash_engine::collectables::quantity_label(
                shelf_items.len(),
                proven_count,
                0,
                0,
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
                                .filter_map(|op| by_outpoint.get(op.as_str()).copied())
                                .collect(),
                        )
                    })
                    .collect(),
                loose: s
                    .loose
                    .iter()
                    .filter_map(|op| by_outpoint.get(op.as_str()).copied())
                    .collect(),
                faces: FacepileList(Arc::new(
                    s.faces
                        .iter()
                        .take(FACE_LIMIT)
                        .map(|f| {
                            (
                                f.outpoint.clone(),
                                snap.item_art
                                    .get(&f.outpoint)
                                    .map(|u| SharedArtworkSrc::new(u.as_str())),
                            )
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
        .filter_map(|op| by_outpoint.get(op.as_str()).copied())
        .collect();
    (shelves, loose)
}

fn compute_grouped_inventory(
    snap: &WalletSnapshot,
    services: &AppServices,
    chain: &str,
    q: &str,
) -> Arc<GroupedInventory> {
    let searching = !q.trim().is_empty();
    let filtered: Vec<usize> = if searching {
        snap.items
            .iter()
            .enumerate()
            .filter(|(_, item)| item_matches(item, snap, q))
            .map(|(idx, _)| idx)
            .collect()
    } else {
        (0..snap.items.len()).collect()
    };
    let filtered_empty = filtered.is_empty();
    let (shelves, ungrouped) = group_by_identity(&filtered, snap, services, chain);
    Arc::new(GroupedInventory {
        filtered_empty,
        visible_indices: filtered,
        shelves,
        ungrouped,
    })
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
                onclick: move |_| {
                    nav_child.set(Some(NavChild::CollectableDetails(outpoint.clone())));
                },
                div { class: "collectable-media",
                    if let Some(art_url) = art_url {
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
                    onclick: move |_| {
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
                onclick: move |_| {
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
                    onclick: move |_| {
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
    item_indices: &[usize],
    snap: &WalletSnapshot,
    grid: bool,
    selected_set: &BTreeSet<String>,
    nav_child: Signal<Option<NavChild>>,
    selected_outpoints: Signal<BTreeSet<String>>,
    dock_spec: Option<Signal<Option<DockSpec>>>,
    mut shelf_view: Signal<(Option<String>, BTreeMap<String, usize>)>,
) -> Element {
    let shown = section_visible_count(&shelf_view.read().1, section_key, item_indices.len());
    let remaining = item_indices.len().saturating_sub(shown);
    let next_limit = shown.saturating_add(ITEMS_PAGE_SIZE);
    let more_key = section_key.to_string();
    let list_el = if grid {
        rsx! {
            ul { class: "collection-grid collectables-grid",
                for &idx in item_indices.iter().take(shown) {
                    { let item = &snap.items[idx];
                      collect_grid_card(
                        item,
                        snap.item_art.get(&item.outpoint).cloned(),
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
                for &idx in item_indices.iter().take(shown) {
                    { let item = &snap.items[idx];
                      collect_list_row(
                        item,
                        snap.item_art.get(&item.outpoint).cloned(),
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
                    onclick: move |_| {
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

/// 1:1 port of `src/components/InventoryPanel.tsx`: issuer shelves (accordion, one open),
/// nested collections, "No issuer" section, group select and the selection dock.
#[component]
pub fn InventoryPanel(
    #[props(default = "main".to_string())] chain: String,
    snap: WalletSnapshot,
    view: Signal<CollectionView>,
    mut nav_child: Signal<Option<NavChild>>,
    #[props(default)] selected_outpoints_ext: Option<Signal<BTreeSet<String>>>,
    #[props(default)] dock_spec: Option<Signal<Option<DockSpec>>>,
    #[props(default)] dock_trigger: Option<Signal<DockTrigger>>,
) -> Element {
    let services = use_context::<Arc<AppServices>>();
    let mut query = use_signal(String::new);
    let local_selected = use_signal(BTreeSet::<String>::new);
    let mut selected_outpoints = selected_outpoints_ext.unwrap_or(local_selected);
    let mut shelf_view = use_signal(|| (Option::<String>::None, BTreeMap::<String, usize>::new()));
    let last_prefetch_key =
        use_hook(|| std::rc::Rc::new(std::cell::RefCell::new((String::new(), 0usize))));
    type GroupCacheKey = (usize, usize, usize, String, String);
    let last_grouped =
        use_hook(|| std::rc::Rc::new(std::cell::RefCell::new(Option::<Arc<GroupedInventory>>::None)));
    let mut last_seq = use_signal(|| dock_trigger.map(|t| t.read().seq).unwrap_or_default());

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
    let mut terms: Vec<String> = if searching {
        q.split(',').map(str::trim).map(ToString::to_string).collect()
    } else {
        Vec::new()
    };
    let draft = terms.pop().unwrap_or_default();
    terms.retain(|term| !term.is_empty());
    let suggestions = if searching {
        let held: Vec<_> = snap.items.iter().map(|i| read_item(i, &snap)).collect();
        handcash_engine::collectables::suggestions(&draft, &terms, &held, 6)
    } else {
        Vec::new()
    };
    let cur_view = *view.read();
    let grid = cur_view == CollectionView::Grid;
    let open_key = shelf_view.read().0.clone();

    let cache_key: GroupCacheKey = (
        Arc::as_ptr(&snap.items) as usize,
        Arc::as_ptr(&snap.item_meta) as usize,
        Arc::as_ptr(&snap.item_art) as usize,
        chain.clone(),
        q.clone(),
    );
    let sync_grouped: Option<Arc<GroupedInventory>> = if snap.items.is_empty() {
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

    let needs_bg_group = !snap.items.is_empty() && sync_grouped.is_none();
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
                    g.visible_indices
                        .iter()
                        .filter_map(|&idx| snap.items.get(idx).map(|i| i.outpoint.as_str()))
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
            g.visible_indices
                .iter()
                .filter_map(|&idx| snap.items.get(idx))
                .filter(|item| selected_set.contains(&item.outpoint))
                .map(|item| item.outpoint.clone())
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

    // Selection dock: Cancel (danger) · Burn (N) · Send (N), matching TS `InventoryPanel.tsx`.
    if let Some(mut dock) = dock_spec {
        let desired = selection_dock_spec(selected_ordered.len());
        if *dock.peek() != desired {
            dock.set(desired);
        }
    }
    use_effect(move || {
        let Some(trigger) = dock_trigger else {
            return;
        };
        let trig = *trigger.read();
        if trig.seq == *last_seq.peek() {
            return;
        }
        last_seq.set(trig.seq);
        let all: Vec<String> = selected_ordered_ref.borrow().clone();
        match trig.action_id {
            "cancel-selection" => {
                selected_outpoints.set(BTreeSet::new());
                if let Some(mut dock) = dock_spec {
                    dock.set(None);
                }
            }
            "burn-selected" if !all.is_empty() => {
                nav_child.set(Some(NavChild::BurnCollectables(all)))
            }
            "send-selected" if !all.is_empty() => {
                nav_child.set(Some(NavChild::SendCollectables(all)))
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
                    if !snap.items.is_empty() {
                        div { class: "field collectables-search-field",
                            input {
                                id: "collectables-search-input",
                                r#type: "search",
                                aria_label: "Search collectables by name, trait or id",
                                placeholder: "Name, trait or id",
                                value: "{query}",
                                oninput: move |e| query.set(e.value()),
                            }
                            if !suggestions.is_empty() {
                                div { class: "collectables-search-suggestions", role: "group", aria_label: "Search suggestions",
                                    for suggestion in suggestions {
                                        {
                                            let mut next = terms.clone();
                                            next.push(suggestion.term.clone());
                                            let next_query = format!("{}, ", next.join(", "));
                                            rsx! {
                                                button {
                                                    r#type: "button",
                                                    key: "{suggestion.term}",
                                                    onclick: move |_| query.set(next_query.clone()),
                                                    "{suggestion.label} · {suggestion.kind} ({suggestion.count})"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    CollectionViewToggle { view }
                }
            }

            if snap.items.is_empty() {
                EmptyState {
                    icon: Some(rsx! { CollectablesIcon { size: 28 } }),
                    title: "No collectables here",
                    body: Some("Items and tokens sent to this wallet show up here.".into()),
                }
            } else {
                div { class: "nav-section-scroll-body",
                    if let Some(ref grouped) = active_grouped {
                        if grouped.filtered_empty {
                            div { class: "friends-empty",
                                strong { "No collectables found" }
                                span { "Try another name, trait, origin, or id." }
                            }
                        } else {
                            section { class: "collect-items-section", aria_label: "Issuers and items",
                                div { class: "collect-collections",
                                    for shelf in grouped.shelves.iter().take(shelves_shown) {
                                        {
                                            let open = open_key.as_deref() == Some(shelf.key.as_str());
                                            let shelf_selected = if selected_set.is_empty() {
                                                0
                                            } else {
                                                shelf
                                                    .items
                                                    .iter()
                                                    .filter(|&&idx| selected_set.contains(&snap.items[idx].outpoint))
                                                    .count()
                                            };
                                            let all_selected = !shelf.items.is_empty() && shelf_selected == shelf.items.len();
                                            let some_selected = shelf_selected > 0 && !all_selected;
                                            let shelf_item_indices = Arc::clone(&shelf.items);
                                            let snap_items_arc = Arc::clone(&snap.items);
                                            let toggle_key = shelf.key.clone();
                                            let faces = shelf.faces.clone();
                                            let collections = &shelf.collections;
                                            let uncollected = &shelf.loose;
                                            rsx! {
                                                div {
                                                    class: "collect-collection",
                                                    key: "{shelf.key}",
                                                    "data-state": if open { "open" } else { "closed" },
                                                    "data-selected": if all_selected { Some("all") } else if some_selected { Some("some") } else { None },
                                                    div { class: "collect-collection-head",
                                                        button {
                                                            r#type: "button",
                                                            class: "collect-collection-trigger",
                                                            "aria-expanded": "{open}",
                                                            onclick: move |_| {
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
                                                        disabled: shelf.items.is_empty(),
                                                        label: if all_selected { format!("Deselect {}", shelf.label) } else { format!("Select {}", shelf.label) },
                                                        on_change: move |_on: bool| {
                                                            let mut next = selected_outpoints.peek().clone();
                                                            let all_now = !shelf_item_indices.is_empty()
                                                                && shelf_item_indices.iter().all(|&idx| {
                                                                    snap_items_arc
                                                                        .get(idx)
                                                                        .is_some_and(|it| next.contains(&it.outpoint))
                                                                });
                                                            if all_now {
                                                                for &idx in shelf_item_indices.iter() {
                                                                    if let Some(it) = snap_items_arc.get(idx) {
                                                                        next.remove(&it.outpoint);
                                                                    }
                                                                }
                                                            } else {
                                                                for &idx in shelf_item_indices.iter() {
                                                                    if let Some(it) = snap_items_arc.get(idx) {
                                                                        next.insert(it.outpoint.clone());
                                                                    }
                                                                }
                                                            }
                                                            let count = next.len();
                                                            trace_collect_select(&format!("shelf.on_change all_now={all_now} count={count} has_dock={}", dock_spec.is_some()));
                                                            selected_outpoints.set(next);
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
                                        onclick: move |_| {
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
                    div { key: "{i}", "data-aeon-part": "chip",
                        span { "data-aeon-part": "value", title: "{value}", "{value}" }
                        span { "data-aeon-part": "label", "{label}" }
                    }
                }
            }
        }
    }
}

/// TS `MetaRow`: label + click-to-copy mono value.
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
                onclick: move |_| toast_copy(toast, &format!("{label} copied"), &value),
                "{shown}"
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
fn save_image(art_url: String, name: String, mut toast: Signal<Option<ToastNotice>>) {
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
        let Some(path) = crate::platform::save_file_async(&file_name, "Image", &[ext]).await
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
    let mut last_seq = use_signal(|| dock_trigger.read().seq);

    let item = snap.items.iter().find(|i| i.outpoint == outpoint).cloned();
    let art_url = item
        .as_ref()
        .and_then(|i| snap.item_art.get(&i.outpoint).cloned());

    let desired_dock = item.as_ref().map(|_| {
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
                    "Save image",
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
        use_effect(move || {
            let trig = *dock_trigger.read();
            if trig.seq == *last_seq.peek() {
                return;
            }
            last_seq.set(trig.seq);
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
        ("brc150", _) => "BRC-150 tip-to-origin lineage verified".to_string(),
        (_, "invalid") => format!(
            "BRC-150 lineage {}",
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

    let issuer_key = non_empty(item.issuer_key.as_deref())
        .or_else(|| non_empty(meta.signer.as_deref()))
        .map(ToString::to_string);
    let issuer_label: &'static str = if meta.issuer_attested {
        "Issuer"
    } else {
        "Issuer claim"
    };
    let bap_id = non_empty(meta.bap_id.as_deref()).map(ToString::to_string);
    let collection_id = non_empty(meta.collection_id.as_deref()).map(ToString::to_string);
    let app_line = non_empty(meta.app.as_deref()).map(ToString::to_string);

    let missing_issuer_profile = (non_empty(item.issuer_key.as_deref()).is_some() || bap_id.is_some())
        && issuer
            .as_ref()
            .is_some_and(|v| matches!(v.state, "key" | "claim" | "unconfirmed"));
    let svc_sync = Arc::clone(&services);
    let mut toast_sync = toast;

    rsx! {
        div {
            class: "nav-child-panel collectable-details",
            "data-aeon-scope": "collectable-details",
            "data-aeon-state": "ready",

            div { class: "collectable-details-hero",
                div { class: "collectable-media collectable-media-md",
                    if let Some(ref art) = art_url {
                        ArtworkImage { class: "collectable-img", src: art.clone(), alt: item.name.clone() }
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
                            onclick: move |_| {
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
                        "{auth_label}"
                    }
                }
            }

            TraitStrip { title: "Traits", rows: meta.traits.clone() }
            TraitStrip { title: "Details", rows: details }

            dl { class: "collectable-details-meta",
                if let Some(key) = issuer_key {
                    MetaRow { label: issuer_label, value: key, toast }
                }
                if let Some(id) = bap_id {
                    MetaRow { label: "Profile ID", value: id, toast }
                }
                if let Some(cid) = collection_id {
                    MetaRow { label: "Collection", value: cid, toast }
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

fn preview_media(items: &[ItemCardRow], snap: &WalletSnapshot) -> Element {
    rsx! {
        for item in items.iter().take(3) {
            div { class: "collectable-media collectable-media-sm", key: "{item.outpoint}",
                if let Some(art) = snap.item_art.get(&item.outpoint) {
                    ArtworkImage { class: "collectable-img", src: art.clone(), alt: item.name.clone(), width: 48, height: 48 }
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
    let mut last_seq = use_signal(|| dock_trigger.read().seq);

    let items = pick_items(&snap, &outpoints);
    let batch = items.len() > 1;
    let raw_to = send_chart.context().to.clone();
    let parsed = classify_recipient(&raw_to);
    let is_confirming = matches!(send_chart.state(), AssetSendState::Confirming);
    let state_attr = send_chart.state_attr();

    let desired_dock = (!items.is_empty()).then(|| {
        if is_confirming {
            DockSpec {
                aria_label: "Confirm collectable transfer",
                secondary: Some(DockActionSpec::new(
                    "cancel",
                    "Cancel",
                    ActionTone::Danger,
                    ActionIcon::Close,
                )),
                primary: DockActionSpec::new(
                    "confirm",
                    "Confirm",
                    ActionTone::Primary,
                    ActionIcon::Check,
                )
                .disabled(true),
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

    {
        let first = items.first().map(|i| i.outpoint.clone());
        use_effect(move || {
            let trig = *dock_trigger.read();
            if trig.seq == *last_seq.peek() {
                return;
            }
            last_seq.set(trig.seq);
            match trig.action_id {
                "cancel" => match (batch, first.clone()) {
                    (false, Some(op)) => nav_child.set(Some(NavChild::CollectableDetails(op))),
                    _ => nav_child.set(None),
                },
                "review" => send_chart.send(AssetSendEvent::Review),
                "confirm" => {
                    // Gated until native 1Sat broadcast + crypto review (Phase 9).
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

            if !is_confirming {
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
                                        oninput: move |e| {
                                            send_chart.send(AssetSendEvent::Edit {
                                                to: Some(e.value()),
                                                quantity: None,
                                                friend_label: None,
                                                payee_identity_key: None,
                                            });
                                        },
                                    }
                                }
                                if let Some(ref kind) = parsed {
                                    p { class: "send-resolved", aria_live: "polite",
                                        "Sending to "
                                        strong { "{kind.display_label()}" }
                                    }
                                } else if !raw_to.trim().is_empty() {
                                    p { class: "error", role: "status",
                                        "Enter a valid BSV address, $handle, or wallet key."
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
                                "data-aeon-state": "ready",
                                "Ready to sign and broadcast collectable transfer."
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
        estimated_fee_sats: (bytes * 100).div_ceil(1000),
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
    let mut last_seq = use_signal(|| dock_trigger.read().seq);

    let wanted: BTreeSet<&str> = outpoints.iter().map(String::as_str).collect();
    let items = pick_items(&snap, &outpoints);
    let batch = wanted.len() > 1;
    let complete = !items.is_empty() && items.len() == wanted.len();
    let is_confirming = matches!(burn_chart.state(), AssetBurnUiState::Confirming);
    let state_attr = burn_chart.state_attr();

    let desired_dock = complete.then(|| {
        if is_confirming {
            DockSpec {
                aria_label: "Confirm permanent burn",
                secondary: Some(DockActionSpec::new(
                    "back",
                    "Back",
                    ActionTone::Danger,
                    ActionIcon::Close,
                )),
                primary: DockActionSpec::new(
                    "confirm-burn",
                    "Confirm burn",
                    ActionTone::Danger,
                    ActionIcon::Fire,
                )
                .disabled(true),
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

    {
        let first = items.first().map(|i| i.outpoint.clone());
        use_effect(move || {
            let trig = *dock_trigger.read();
            if trig.seq == *last_seq.peek() {
                return;
            }
            last_seq.set(trig.seq);
            match trig.action_id {
                "cancel" => match (batch, first.clone()) {
                    (false, Some(op)) => nav_child.set(Some(NavChild::CollectableDetails(op))),
                    _ => nav_child.set(None),
                },
                "review" => burn_chart.send(AssetBurnUiEvent::Review),
                "back" => burn_chart.send(AssetBurnUiEvent::Back),
                "confirm-burn" => {
                    // Gated until native burn broadcast + crypto review (Phase 9).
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
    let first_art = snap.item_art.get(&first.outpoint).cloned();

    rsx! {
        div {
            class: "nav-child-panel send-panel burn-panel",
            "data-aeon-scope": "asset-burn",
            "data-aeon-state": "{state_attr}",

            div { class: if is_confirming { "send-stage send-stage-confirm" } else { "send-stage send-stage-edit" },
                div { class: if is_confirming { "send-layout send-layout-confirm" } else { "send-layout" },
                    div { class: "send-amount-hero send-collectable-hero",
                        div { class: "send-collectable-preview",
                            span { class: "burn-hero-media", "aria-hidden": "true",
                                if batch {
                                    span { class: "burn-batch-preview", "aria-hidden": "true",
                                        for item in items.iter().take(3) {
                                            if let Some(art) = snap.item_art.get(&item.outpoint) {
                                                ArtworkImage { key: "{item.outpoint}", src: art.clone(), width: 40, height: 40 }
                                            } else {
                                                CollectablesIcon { key: "{item.outpoint}", size: 20 }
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
                            p {
                                class: "burn-note",
                                "data-aeon-state": "ready",
                                "Ready to sign and broadcast burn transaction."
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
        let tokens = aeon_native::theme::tokens_for(aeon_native::AeonTheme::Handcash, aeon_native::AeonMode::Dark);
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
        let tokens = aeon_native::theme::tokens_for(aeon_native::AeonTheme::Handcash, aeon_native::AeonMode::Dark);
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
        let tokens = aeon_native::theme::tokens_for(aeon_native::AeonTheme::Handcash, aeon_native::AeonMode::Dark);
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
                "data:image/png;base64,iVBORw0KGgo=".to_string(),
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
}
