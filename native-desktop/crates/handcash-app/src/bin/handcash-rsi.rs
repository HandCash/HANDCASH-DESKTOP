// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Headless RSI render and scorecard evaluation harness for HandCash Desktop (`handcash-aeon`).
//! Renders declared fixtures from `tests/render/states/*.json` into `.alignity/renders/`,
//! writing `<fixture>--<theme>--<width>.png`, `<fixture>--<theme>--<width>.state.json`,
//! and `scorecard.json` compatible with Alignity's Renders & RSI panel.

use aeon_native::{AeonNativeSession, HeadlessRenderOptions, HeadlessRenderer, NodeId, RenderedFrame};
use dioxus::html::input_data::MouseButton;
use dioxus::prelude::*;
use handcash_app::theme::AppearancePreference;
use handcash_app::{AppServices, HandCashApp, SessionSummary};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Deserialize)]
struct FixtureFile {
    group: String,
    themes: Vec<String>,
    widths: Vec<u32>,
    #[serde(default = "default_height")]
    height: u32,
    fixtures: Vec<IdentityFixtureSpec>,
}

fn default_height() -> u32 {
    760
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IdentityFixtureSpec {
    name: String,
    about: String,
    #[serde(default = "default_chain")]
    chain: String,
    claimed_handle: Option<String>,
    #[serde(default)]
    friends: Vec<FriendSpec>,
    profile: Option<ProfileSpec>,
    #[serde(default)]
    imported_signer: bool,
    #[serde(default = "default_action")]
    action: String,
    expected: ExpectedSpec,
}

fn default_chain() -> String {
    "main".to_string()
}

fn default_action() -> String {
    "none".to_string()
}

#[derive(Debug, Deserialize)]
struct FriendSpec {
    recipient: String,
    label: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ProfileSpec {
    name: String,
    description: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExpectedSpec {
    handle_state: String,
    public_identities_state: String,
    min_cards: usize,
    #[serde(default)]
    expect_bap_id: bool,
}

fn find_visible_identity_tab(session: &AeonNativeSession) -> Option<NodeId> {
    session
        .tree
        .nodes
        .iter()
        .flatten()
        .find(|n| {
            n.tag() == Some("button")
                && n.attr("role") == Some("tab")
                && n.attr("title") == Some("Identity")
                && node_rect(session, n.id).is_some_and(|r| r.w > 10.0 && r.h > 10.0)
        })
        .map(|n| n.id)
}

#[derive(Debug, Clone, Copy)]
struct RectBox {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl RectBox {
    fn right(&self) -> f32 {
        self.x + self.w
    }
    fn bottom(&self) -> f32 {
        self.y + self.h
    }
    fn is_valid(&self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && self.w.is_finite()
            && self.h.is_finite()
            && self.w >= 0.0
            && self.h >= 0.0
    }
    fn overlaps(&self, other: &RectBox, tol: f32) -> bool {
        self.w > 0.0
            && self.h > 0.0
            && other.w > 0.0
            && other.h > 0.0
            && self.x + tol < other.right()
            && other.x + tol < self.right()
            && self.y + tol < other.bottom()
            && other.y + tol < self.bottom()
    }
    fn to_json(&self) -> Value {
        json!({
            "x": (self.x * 100.0).round() / 100.0,
            "y": (self.y * 100.0).round() / 100.0,
            "width": (self.w * 100.0).round() / 100.0,
            "height": (self.h * 100.0).round() / 100.0,
        })
    }
}

fn node_rect(session: &AeonNativeSession, id: NodeId) -> Option<RectBox> {
    let r = session.layout.get(id)?.abs_rect;
    Some(RectBox {
        x: r.x,
        y: r.y,
        w: r.width,
        h: r.height,
    })
}

fn has_class(session: &AeonNativeSession, id: NodeId, cls: &str) -> bool {
    session
        .tree
        .get(id)
        .and_then(|n| n.attr("class"))
        .is_some_and(|c| c.split_whitespace().any(|tok| tok == cls))
}

fn find_all_class(session: &AeonNativeSession, cls: &str) -> Vec<NodeId> {
    session
        .tree
        .nodes
        .iter()
        .flatten()
        .filter(|n| {
            n.attr("class")
                .is_some_and(|c| c.split_whitespace().any(|tok| tok == cls))
        })
        .map(|n| n.id)
        .collect()
}

fn find_by_scope(session: &AeonNativeSession, scope: &str) -> Option<NodeId> {
    session
        .tree
        .nodes
        .iter()
        .flatten()
        .find(|n| n.attr("data-aeon-scope") == Some(scope))
        .map(|n| n.id)
}

fn find_all_part_within(session: &AeonNativeSession, root: NodeId, part: &str) -> Vec<NodeId> {
    session
        .tree
        .nodes
        .iter()
        .flatten()
        .filter(|n| {
            n.attr("data-aeon-part") == Some(part)
                && (n.id == root || session.tree.ancestors(n.id).contains(&root))
        })
        .map(|n| n.id)
        .collect()
}

fn find_button_by_text(session: &AeonNativeSession, label: &str) -> Option<NodeId> {
    session
        .tree
        .nodes
        .iter()
        .flatten()
        .find(|n| {
            n.tag() == Some("button")
                && session.tree.nodes.iter().flatten().any(|t| {
                    t.text().map(str::trim) == Some(label)
                        && session.tree.ancestors(t.id).contains(&n.id)
                })
        })
        .map(|n| n.id)
}

fn click_node(session: &mut AeonNativeSession, id: NodeId, viewport_h: f32) -> Result<(), String> {
    for _ in 0..32 {
        let rect = node_rect(session, id).ok_or_else(|| format!("missing layout for {id:?}"))?;
        let (x, y) = (rect.x + rect.w / 2.0, rect.y + rect.h / 2.0);
        if rect.y >= 0.0
            && rect.bottom() <= viewport_h + 1.0
            && session
                .hit_test(x, y)
                .is_some_and(|hit| hit == id || session.tree.ancestors(hit).contains(&id))
        {
            break;
        }
        let scroller = session
            .tree
            .ancestors(id)
            .into_iter()
            .find(|&anc| {
                session
                    .tree
                    .get(anc)
                    .is_some_and(|n| n.scroll.max_scroll_y() > 0.0)
            })
            .ok_or_else(|| format!("offscreen control {id:?} has no scroller (rect={rect:?})"))?;
        let bounds = node_rect(session, scroller).ok_or("scroller has no layout")?;
        let scroll_y = (bounds.y.max(0.0) + bounds.bottom().min(viewport_h)) / 2.0;
        let delta = (scroll_y - y).clamp(-180.0, 180.0);
        let dy = if delta.abs() < 4.0 { if y < scroll_y { 24.0 } else { -24.0 } } else { delta };
        session.dispatch_wheel(bounds.x + bounds.w / 2.0, scroll_y, 0.0, dy);
    }
    let rect = node_rect(session, id).ok_or_else(|| format!("missing layout for {id:?}"))?;
    if rect.w <= 0.0 || rect.h <= 0.0 {
        return Err(format!("control {id:?} has zero size: {rect:?}"));
    }
    let (x, y) = (rect.x + rect.w / 2.0, rect.y + rect.h / 2.0);
    session.dispatch_pointer_move(x, y);
    let hit = session
        .hit_test(x, y)
        .ok_or_else(|| format!("hit_test missed control {id:?} at ({x},{y})"))?;
    if hit != id && !session.tree.ancestors(hit).contains(&id) {
        return Err(format!(
            "control {id:?} covered at ({x},{y}) by {hit:?} (class={:?})",
            session.tree.get(hit).and_then(|n| n.attr("class"))
        ));
    }
    session.dispatch_pointer_down(x, y, MouseButton::Primary);
    session.dispatch_pointer_up(x, y, MouseButton::Primary);
    session.sync();
    Ok(())
}

fn frame_mean_luma_in_rect(frame: &RenderedFrame, r: RectBox) -> Option<f32> {
    let x0 = (r.x.max(0.0).floor() as u32).min(frame.width);
    let y0 = (r.y.max(0.0).floor() as u32).min(frame.height);
    let x1 = (r.right().ceil() as u32).min(frame.width);
    let y1 = (r.bottom().ceil() as u32).min(frame.height);
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    let mut sum = 0.0f64;
    let mut count = 0u64;
    for y in y0..y1 {
        for x in x0..x1 {
            if let Some([r, g, b, _]) = frame.pixel(x, y) {
                sum += 0.2126 * r as f64 + 0.7152 * g as f64 + 0.0722 * b as f64;
                count += 1;
            }
        }
    }
    (count > 0).then_some((sum / count as f64) as f32)
}

fn frame_border_luma(frame: &RenderedFrame) -> f32 {
    let mut sum = 0.0f64;
    let mut count = 0u64;
    let strip = 6.min(frame.width).min(frame.height);
    for y in 0..strip {
        for x in 0..frame.width {
            if let Some([r, g, b, _]) = frame.pixel(x, y) {
                sum += 0.2126 * r as f64 + 0.7152 * g as f64 + 0.0722 * b as f64;
                count += 1;
            }
        }
    }
    if count == 0 {
        0.0
    } else {
        (sum / count as f64) as f32
    }
}

fn frame_has_variance(frame: &RenderedFrame) -> bool {
    let first = frame.pixel(0, 0).unwrap_or([0, 0, 0, 255]);
    let mut distinct = 0usize;
    for y in (0..frame.height).step_by(4) {
        for x in (0..frame.width).step_by(4) {
            if let Some(px) = frame.pixel(x, y) {
                if px[0].abs_diff(first[0]) > 8
                    || px[1].abs_diff(first[1]) > 8
                    || px[2].abs_diff(first[2]) > 8
                {
                    distinct += 1;
                    if distinct > 120 {
                        return true;
                    }
                }
            }
        }
    }
    false
}

#[derive(Debug)]
struct ShotEval {
    fixture: String,
    theme: String,
    width: u32,
    mount_ms: f64,
    paint_ms: f64,
    total_nodes: usize,
    invalid_rects: usize,
    overflows: Vec<String>,
    section_overlaps: Vec<String>,
    card_issues: Vec<String>,
    hero_issues: Vec<String>,
    metadata_issues: Vec<String>,
    public_id_issues: Vec<String>,
    visual_issues: Vec<String>,
    frame: RenderedFrame,
}

impl ShotEval {
    fn all_issues_count(&self) -> usize {
        self.invalid_rects
            + self.overflows.len()
            + self.section_overlaps.len()
            + self.card_issues.len()
            + self.hero_issues.len()
            + self.metadata_issues.len()
            + self.public_id_issues.len()
            + self.visual_issues.len()
    }
}

fn build_services_for_fixture(
    spec: &IdentityFixtureSpec,
    temp_dir: &Path,
) -> Result<(Arc<AppServices>, SessionSummary), String> {
    let svc = AppServices::open_in(temp_dir.to_path_buf(), false)?;
    let (summary, _phrase) = svc.create_vault("alice", "rsi-fixture-pass", &spec.chain)?;

    if let Some(ref handle) = spec.claimed_handle {
        let clean = handle.trim().trim_start_matches(['$', '@']);
        let key = format!(
            "handcash.brc100.claimedHandle:wallet:{}:{}:{}",
            summary.chain,
            summary.account_index,
            summary.identity_key.to_ascii_lowercase()
        );
        let payload = json!({
            "handle": clean,
            "display": format!("${clean}"),
            "identityKey": summary.identity_key,
        });
        svc.durable.set(&key, &payload.to_string(), false);
    }

    for f in &spec.friends {
        svc.add_friend(&f.recipient, f.label.as_deref())?;
    }

    if let Some(ref prof) = spec.profile {
        svc.save_public_identity_profile(
            &summary,
            &summary.identity_key,
            &prof.name,
            &prof.description,
            None,
        )?;
    }

    if spec.imported_signer {
        // Deterministic test-only private key (never holds funds).
        let test_priv = "1111111111111111111111111111111111111111111111111111111111111111";
        svc.import_issuer_private_key(&summary, test_priv)?;
    }

    Ok((svc, summary))
}

fn eval_shot(
    renderer: &mut HeadlessRenderer,
    spec: &IdentityFixtureSpec,
    theme: &str,
    width: u32,
    height: u32,
    out_dir: &Path,
) -> Result<ShotEval, String> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let safe_name = spec.name.replace('/', "--");
    let temp_dir = std::env::temp_dir().join(format!(
        "hc-rsi-{safe_name}-{theme}-{width}-{}-{nanos}",
        std::process::id()
    ));
    let (svc, _profile) = build_services_for_fixture(spec, &temp_dir)?;

    let dark = theme == "dark";
    svc.save_appearance(if dark {
        AppearancePreference::Dark
    } else {
        AppearancePreference::Light
    });
    let t_mount = Instant::now();
    let dom = VirtualDom::new(HandCashApp);
    dom.provide_root_context(Arc::clone(&svc));
    let mut session = AeonNativeSession::from_virtual_dom(dom, width as f32, height as f32);
    let mount_ms = t_mount.elapsed().as_secs_f64() * 1000.0;

    // Navigate to the real Identity tab in the full HandCashApp.
    let mut action_errors: Vec<String> = Vec::new();
    match find_visible_identity_tab(&session) {
        Some(tab_id) => {
            if let Err(e) = click_node(&mut session, tab_id, height as f32) {
                action_errors.push(format!("Identity tab click failed: {e}"));
            }
        }
        None => action_errors.push("missing visible Identity nav tab".into()),
    }
    match spec.action.as_str() {
        "compose" => {
            let btn = find_button_by_text(&session, "Add profile")
                .or_else(|| find_button_by_text(&session, "Edit"));
            match btn {
                Some(id) => {
                    if let Err(e) = click_node(&mut session, id, height as f32) {
                        action_errors.push(format!("compose click failed: {e}"));
                    }
                }
                None => action_errors.push("missing Add profile / Edit button".into()),
            }
        }
        "importing" => {
            match find_button_by_text(&session, "More") {
                Some(more_id) => {
                    if let Err(e) = click_node(&mut session, more_id, height as f32) {
                        action_errors.push(format!("More click failed: {e}"));
                    } else {
                        match find_button_by_text(&session, "Import signing key") {
                            Some(imp_id) => {
                                if let Err(e) = click_node(&mut session, imp_id, height as f32) {
                                    action_errors.push(format!("Import signing key click failed: {e}"));
                                }
                            }
                            None => action_errors.push("missing Import signing key menuitem".into()),
                        }
                    }
                }
                None => action_errors.push("missing More button".into()),
            }
        }
        _ => {}
    }

    let t_paint = Instant::now();
    let _ = session.paint_scene();
    let paint_ms = t_paint.elapsed().as_secs_f64() * 1000.0;
    let painted_images = session.painted_images().to_vec();

    let frame = renderer
        .render_session(&mut session, HeadlessRenderOptions::default())
        .map_err(|e| format!("headless render failed: {e}"))?;

    let base_name = format!("{safe_name}--{theme}--{width}");
    let png_path = out_dir.join(format!("{base_name}.png"));
    frame
        .save_png(&png_path)
        .map_err(|e| format!("save_png failed: {e}"))?;

    // --- Layout & visual oracle checks ---
    let total_nodes = session.tree.nodes.iter().flatten().count();
    let mut invalid_rects = 0usize;
    let mut overflows: Vec<String> = Vec::new();
    let deck_id = find_by_scope(&session, "identity-cards");

    for node in session.tree.nodes.iter().flatten() {
        let Some(rect) = node_rect(&session, node.id) else {
            continue;
        };
        if !rect.is_valid() {
            invalid_rects += 1;
            continue;
        }
        if rect.w <= 0.0 || rect.h <= 0.0 {
            continue;
        }
        // Allow items inside horizontal scrollers (`.id-deck`, ticker, etc.) and ellipsized single-line
        // text inside a bounded parent (`overflow: hidden; text-overflow: ellipsis`) to exceed viewport.
        let in_h_scroller = deck_id.is_some_and(|did| {
            node.id != did && session.tree.ancestors(node.id).contains(&did)
        }) || session.tree.ancestors(node.id).into_iter().any(|anc| {
            session.tree.get(anc).is_some_and(|n| {
                n.scroll.max_scroll_x() > 0.0
                    || n.attr("data-aeon-scope") == Some("text-overflow")
                    || n.attr("data-aeon-part") == Some("viewport")
            })
        });
        let in_clipped_ellipsis = node.tag().is_none()
            && session.tree.ancestors(node.id).into_iter().any(|anc| {
                let Some(an) = session.tree.get(anc) else { return false; };
                let clipped_cls = an.attr("class").unwrap_or("").split_whitespace().any(|tok| {
                    matches!(
                        tok,
                        "public-identity-name"
                            | "wallet-account-handle"
                            | "wallet-detail-value"
                            | "nav-breadcrumb-current"
                    )
                });
                clipped_cls
                    && node_rect(&session, anc).is_some_and(|ar| ar.right() <= width as f32 + 2.0)
            });
        if !in_h_scroller && !in_clipped_ellipsis && rect.right() > width as f32 + 2.0 {
            let cls = node.attr("class").unwrap_or("");
            let tag = node.tag().unwrap_or("text");
            overflows.push(format!(
                "{tag}.{cls} right={:.1} > viewport={width}",
                rect.right()
            ));
        }
    }

    // 1. Identity cards deck ratchet
    let mut card_issues: Vec<String> = Vec::new();
    let cards = find_all_class(&session, "id-card");
    if cards.len() < spec.expected.min_cards {
        card_issues.push(format!(
            "expected >= {} cards, got {}",
            spec.expected.min_cards,
            cards.len()
        ));
    }
    if let Some(did) = deck_id {
        if let Some(dr) = node_rect(&session, did) {
            if dr.h < 120.0 {
                card_issues.push(format!(".id-deck height {:.1} < 120px (squeezed)", dr.h));
            }
        } else {
            card_issues.push(".id-deck has no layout rect".into());
        }
    } else {
        card_issues.push("missing data-aeon-scope=identity-cards".into());
    }
    for (idx, &cid) in cards.iter().enumerate() {
        if let Some(cr) = node_rect(&session, cid) {
            if cr.w < 160.0 || cr.h < 100.0 {
                card_issues.push(format!(
                    "card[{idx}] too small: {:.1}x{:.1}",
                    cr.w, cr.h
                ));
            } else {
                let ratio = cr.w / cr.h;
                if !(1.2..=2.0).contains(&ratio) {
                    card_issues.push(format!(
                        "card[{idx}] aspect ratio {:.2} outside ID-1 range 1.2..2.0 ({:.1}x{:.1})",
                        ratio, cr.w, cr.h
                    ));
                }
            }
            // Check internal card parts exist, have size, and are left-aligned (not centered)
            for part_cls in ["id-card-title", "id-card-kind", "id-card-chip", "id-card-number", "id-card-holder"] {
                let found = find_all_class(&session, part_cls)
                    .into_iter()
                    .find(|&pid| session.tree.ancestors(pid).contains(&cid));
                match found.and_then(|pid| node_rect(&session, pid)) {
                    Some(pr) if pr.w > 0.0 && pr.h > 0.0 => {
                        if matches!(part_cls, "id-card-title" | "id-card-chip" | "id-card-number" | "id-card-holder")
                            && pr.x > cr.x + 28.0
                        {
                            card_issues.push(format!(
                                "card[{idx}] .{part_cls} is centered/indented (x={:.1} vs card.x={:.1})",
                                pr.x, cr.x
                            ));
                        }
                    }
                    Some(pr) => card_issues.push(format!("card[{idx}] .{part_cls} zero size {pr:?}")),
                    None => card_issues.push(format!("card[{idx}] missing .{part_cls}")),
                }
            }
            // Verify 2-row ID layout inside .id-card-number
            let num_rows: Vec<_> = find_all_class(&session, "id-card-number-row")
                .into_iter()
                .filter(|&rid| session.tree.ancestors(rid).contains(&cid))
                .collect();
            if num_rows.len() != 2 {
                card_issues.push(format!("card[{idx}] expected 2 .id-card-number-row rows, got {}", num_rows.len()));
            }
            // Verify IPT cards render the HandCash mark icon
            if session.tree.get(cid).and_then(|n| n.attr("data-aeon-state")) == Some("handle") {
                let ipt_mark = find_all_class(&session, "id-card-mark-ipt")
                    .into_iter()
                    .find(|&mid| session.tree.ancestors(mid).contains(&cid));
                if ipt_mark.is_none() {
                    card_issues.push(format!("card[{idx}] IPT card missing .id-card-mark-ipt HandCash icon"));
                }
            }
        } else {
            card_issues.push(format!("card[{idx}] has no layout rect"));
        }
    }

    // 2. Identity hero (QR + identity-meta; no separate handle-ipt section) ratchet
    let mut hero_issues: Vec<String> = Vec::new();
    let qr_frame = find_all_class(&session, "identity-qr-frame").into_iter().next();
    let qr_img = qr_frame.and_then(|fid| {
        session
            .tree
            .nodes
            .iter()
            .flatten()
            .find(|n| n.tag() == Some("img") && session.tree.ancestors(n.id).contains(&fid))
            .map(|n| n.id)
    });
    if find_by_scope(&session, "handle-ipt").is_some() {
        hero_issues.push("unexpected separate handle-ipt section; IPTs must render as cards only".into());
    }
    let meta_box = find_all_class(&session, "identity-meta").into_iter().next();
    if let Some(qimg) = qr_img {
        if let Some(qr) = node_rect(&session, qimg) {
            if (qr.w - 112.0).abs() > 2.0 || (qr.h - 112.0).abs() > 2.0 {
                hero_issues.push(format!("QR img size {:.1}x{:.1} != 112x112", qr.w, qr.h));
            }
            if !painted_images.iter().any(|(nid, _, _)| *nid == qimg) {
                hero_issues.push("QR img missing from painted_images".into());
            }
        } else {
            hero_issues.push("QR img has no layout rect".into());
        }
    } else {
        hero_issues.push("missing QR img inside .identity-qr-frame".into());
    }
    if let Some(fid) = qr_frame {
        if let Some(fr) = node_rect(&session, fid) {
            if let Some(luma) = frame_mean_luma_in_rect(&frame, fr) {
                if luma < 80.0 {
                    hero_issues.push(format!("QR frame rendered too dark (mean luma {luma:.1} < 80)"));
                }
            }
        }
    }
    if let (Some(qr_box_id), Some(mid)) = (
        find_all_class(&session, "identity-qr").into_iter().next(),
        meta_box,
    ) {
        if let (Some(qr), Some(mr)) = (node_rect(&session, qr_box_id), node_rect(&session, mid)) {
            if qr.overlaps(&mr, 1.0) {
                hero_issues.push(format!(".identity-qr ({qr:?}) overlaps .identity-meta ({mr:?})"));
            }
            if width > handcash_app::shell::HANDCASH_COMPACT_BREAKPOINT_PX as u32 && mr.x + 1.0 < qr.right() {
                hero_issues.push(format!(
                    "wide hero should place .identity-meta beside QR (qr.right={:.1}, meta.x={:.1})",
                    qr.right(),
                    mr.x
                ));
            }
        }
    }
    if spec.expected.handle_state == "empty" {
        let claim_btn = find_all_class(&session, "identity-claim-btn").into_iter().next();
        if claim_btn.and_then(|id| node_rect(&session, id)).is_none_or(|r| r.w < 60.0 || r.h < 22.0) {
            hero_issues.push("missing or collapsed .identity-claim-btn in empty handle state".into());
        }
    }

    // 3. Identity metadata list ratchet
    let mut metadata_issues: Vec<String> = Vec::new();
    let net_node = find_all_class(&session, "identity-network").into_iter().next();
    match net_node {
        Some(nid) => {
            let dn = session.tree.get(nid).and_then(|n| n.attr("data-network"));
            if dn != Some(spec.chain.as_str()) {
                metadata_issues.push(format!("data-network={dn:?}, expected {}", spec.chain));
            }
            if node_rect(&session, nid).is_none_or(|r| r.w < 60.0 || r.h < 12.0) {
                metadata_issues.push(".identity-network collapsed".into());
            }
        }
        None => metadata_issues.push("missing .identity-network".into()),
    }
    for fid in find_all_class(&session, "identity-field") {
        let lbl = find_all_class(&session, "identity-field-label")
            .into_iter()
            .find(|&id| session.tree.ancestors(id).contains(&fid));
        let val = session
            .tree
            .nodes
            .iter()
            .flatten()
            .find(|n| n.tag() == Some("strong") && session.tree.ancestors(n.id).contains(&fid))
            .map(|n| n.id);
        if let (Some(lr), Some(vr)) = (
            lbl.and_then(|id| node_rect(&session, id)),
            val.and_then(|id| node_rect(&session, id)),
        ) {
            if lr.overlaps(&vr, 1.0) {
                metadata_issues.push(format!(".identity-field label overlaps value: {lr:?} vs {vr:?}"));
            }
        }
    }
    if spec.expected.expect_bap_id && find_all_class(&session, "identity-bap-id").is_empty() {
        metadata_issues.push("expected .identity-bap-id row".into());
    }

    // 4. Public identities statechart & layout ratchet
    let mut public_id_issues: Vec<String> = action_errors;
    let pub_scope = find_by_scope(&session, "public-identities");
    let observed_pub_state = pub_scope
        .and_then(|id| session.tree.get(id)?.attr("data-aeon-state"))
        .map(ToString::to_string);
    if observed_pub_state.as_deref() != Some(spec.expected.public_identities_state.as_str()) {
        public_id_issues.push(format!(
            "public-identities state={observed_pub_state:?}, expected {}",
            spec.expected.public_identities_state
        ));
    }
    if let Some(ps) = pub_scope {
        match spec.expected.public_identities_state.as_str() {
            "browsing" => {
                let records = find_all_part_within(&session, ps, "record");
                if records.is_empty() {
                    public_id_issues.push("no public-identities records rendered".into());
                }
                for (i, &rid) in records.iter().enumerate() {
                    let av = find_all_class(&session, "public-identity-avatar")
                        .into_iter()
                        .find(|&id| session.tree.ancestors(id).contains(&rid));
                    let main_col = find_all_class(&session, "public-identity-main")
                        .into_iter()
                        .find(|&id| session.tree.ancestors(id).contains(&rid));
                    let acts = find_all_class(&session, "public-identity-actions")
                        .into_iter()
                        .find(|&id| session.tree.ancestors(id).contains(&rid));
                    if let (Some(ar), Some(mr), Some(acr)) = (
                        av.and_then(|id| node_rect(&session, id)),
                        main_col.and_then(|id| node_rect(&session, id)),
                        acts.and_then(|id| node_rect(&session, id)),
                    ) {
                        if ar.overlaps(&mr, 1.0) {
                            public_id_issues.push(format!("record[{i}] avatar overlaps main: {ar:?} vs {mr:?}"));
                        }
                        if mr.overlaps(&acr, 1.0) {
                            public_id_issues.push(format!("record[{i}] main overlaps actions: {mr:?} vs {acr:?}"));
                        }
                        if (ar.w - ar.h).abs() > 2.0 || ar.w < 32.0 {
                            public_id_issues.push(format!("record[{i}] avatar non-square or tiny: {:.1}x{:.1}", ar.w, ar.h));
                        }
                        // Verify avatar child (svg/img) does not overflow avatar box
                        if let Some(av_id) = av {
                            for child in session.tree.nodes.iter().flatten().filter(|n| {
                                (n.tag() == Some("svg") || n.tag() == Some("img"))
                                    && session.tree.ancestors(n.id).contains(&av_id)
                            }) {
                                if let Some(cr) = node_rect(&session, child.id) {
                                    if cr.w > ar.w + 1.0 || cr.h > ar.h + 1.0 {
                                        public_id_issues.push(format!(
                                            "record[{i}] avatar child ({:.1}x{:.1}) overflows .public-identity-avatar ({:.1}x{:.1})",
                                            cr.w, cr.h, ar.w, ar.h
                                        ));
                                    }
                                }
                            }
                        }
                    } else {
                        public_id_issues.push(format!("record[{i}] missing avatar/main/actions layout"));
                    }
                }
            }
            "composing" => {
                let comp = find_all_part_within(&session, ps, "compose").into_iter().next();
                if comp.and_then(|id| node_rect(&session, id)).is_none_or(|r| r.w < 200.0 || r.h < 80.0) {
                    public_id_issues.push("compose form missing or collapsed".into());
                }
            }
            "importing" => {
                let inp = session
                    .tree
                    .nodes
                    .iter()
                    .flatten()
                    .find(|n| n.attr("id") == Some("public-identity-import-key"))
                    .map(|n| n.id);
                if inp.and_then(|id| node_rect(&session, id)).is_none_or(|r| r.w < 120.0 || r.h < 24.0) {
                    public_id_issues.push("import key input missing or collapsed".into());
                }
            }
            _ => {}
        }
    } else {
        public_id_issues.push("missing data-aeon-scope=public-identities".into());
    }

    // 5. Top-level vertical section stacking check inside .nav-section-scroll-body
    let mut section_overlaps: Vec<String> = Vec::new();
    let top_sections: Vec<(&str, Option<RectBox>)> = vec![
        ("id-deck", deck_id.and_then(|id| node_rect(&session, id))),
        (
            "identity-card",
            find_all_class(&session, "identity-card")
                .into_iter()
                .find(|&id| !has_class(&session, id, "identity-compose"))
                .and_then(|id| node_rect(&session, id)),
        ),
        ("public-identities", pub_scope.and_then(|id| node_rect(&session, id))),
    ];
    for i in 0..top_sections.len() {
        for j in (i + 1)..top_sections.len() {
            if let (Some(a), Some(b)) = (top_sections[i].1, top_sections[j].1) {
                if a.overlaps(&b, 1.0) {
                    section_overlaps.push(format!(
                        "{} ({a:?}) overlaps {} ({b:?})",
                        top_sections[i].0, top_sections[j].0
                    ));
                }
            }
        }
    }

    // 6. Visual contrast & non-blank checks
    let mut visual_issues: Vec<String> = Vec::new();
    if !frame_has_variance(&frame) {
        visual_issues.push("rendered PNG appears blank or single-color".into());
    }
    let border_luma = frame_border_luma(&frame);
    if dark && border_luma > 60.0 {
        visual_issues.push(format!("dark theme background too bright (luma={border_luma:.1} > 60)"));
    }
    if !dark && border_luma < 180.0 {
        visual_issues.push(format!("light theme background too dark (luma={border_luma:.1} < 180)"));
    }

    // Write `.state.json` beside PNG
    let state_json = json!({
        "declared": {
            "about": spec.about,
            "fixture": spec.name,
            "theme": theme,
            "width": width,
            "height": height,
        },
        "observed": {
            "identity": { "value": "ready" },
            "handle-ipt": { "value": "removed" },
            "public-identities": { "value": observed_pub_state.clone().unwrap_or_else(|| "missing".into()) },
            "identity-cards": { "value": format!("{} cards", cards.len()) },
        },
        "layout": {
            "total_nodes": total_nodes,
            "invalid_rects": invalid_rects,
            "overflows": overflows,
            "section_overlaps": section_overlaps,
            "card_issues": card_issues,
            "hero_issues": hero_issues,
            "metadata_issues": metadata_issues,
            "public_id_issues": public_id_issues,
            "visual_issues": visual_issues,
            "border_luma": (border_luma * 10.0).round() / 10.0,
            "mount_ms": (mount_ms * 100.0).round() / 100.0,
            "paint_ms": (paint_ms * 100.0).round() / 100.0,
            "rects": {
                "deck": deck_id.and_then(|id| node_rect(&session, id)).map(|r| r.to_json()),
                "first_card": cards.first().and_then(|&id| node_rect(&session, id)).map(|r| r.to_json()),
                "first_card_top": find_all_class(&session, "id-card-top").first().and_then(|&id| node_rect(&session, id)).map(|r| r.to_json()),
                "first_card_chip": find_all_class(&session, "id-card-chip").first().and_then(|&id| node_rect(&session, id)).map(|r| r.to_json()),
                "first_card_number": find_all_class(&session, "id-card-number").first().and_then(|&id| node_rect(&session, id)).map(|r| r.to_json()),
                "first_card_bottom": find_all_class(&session, "id-card-bottom").first().and_then(|&id| node_rect(&session, id)).map(|r| r.to_json()),
                "qr_frame": qr_frame.and_then(|id| node_rect(&session, id)).map(|r| r.to_json()),
                "identity_meta": meta_box.and_then(|id| node_rect(&session, id)).map(|r| r.to_json()),
                "identity_list": find_all_class(&session, "identity-list").first().and_then(|&id| node_rect(&session, id)).map(|r| r.to_json()),
                "identity_field": find_all_class(&session, "identity-field").first().and_then(|&id| node_rect(&session, id)).map(|r| r.to_json()),
                "identity_field_label": find_all_class(&session, "identity-field-label").first().and_then(|&id| node_rect(&session, id)).map(|r| r.to_json()),
                "identity_network": find_all_class(&session, "identity-network").first().and_then(|&id| node_rect(&session, id)).map(|r| r.to_json()),
                "identity_note": find_all_class(&session, "identity-note").first().and_then(|&id| node_rect(&session, id)).map(|r| r.to_json()),
                "public_identities": pub_scope.and_then(|id| node_rect(&session, id)).map(|r| r.to_json()),
                "public_id_head": find_all_class(&session, "public-identities-head").first().and_then(|&id| node_rect(&session, id)).map(|r| r.to_json()),
                "public_id_record": pub_scope.and_then(|ps| find_all_part_within(&session, ps, "record").into_iter().next()).and_then(|id| node_rect(&session, id)).map(|r| r.to_json()),
                "public_id_avatar": find_all_class(&session, "public-identity-avatar").first().and_then(|&id| node_rect(&session, id)).map(|r| r.to_json()),
                "public_id_main": find_all_class(&session, "public-identity-main").first().and_then(|&id| node_rect(&session, id)).map(|r| r.to_json()),
                "public_id_name": find_all_class(&session, "public-identity-name").first().and_then(|&id| node_rect(&session, id)).map(|r| r.to_json()),
                "public_id_actions": find_all_class(&session, "public-identity-actions").first().and_then(|&id| node_rect(&session, id)).map(|r| r.to_json()),
                "compose": pub_scope.and_then(|ps| find_all_part_within(&session, ps, "compose").into_iter().next()).and_then(|id| node_rect(&session, id)).map(|r| r.to_json()),
            }
        }
    });
    let state_path = out_dir.join(format!("{base_name}.state.json"));
    std::fs::write(&state_path, serde_json::to_string_pretty(&state_json).unwrap())
        .map_err(|e| format!("write state.json failed: {e}"))?;

    let _ = std::fs::remove_dir_all(&temp_dir);

    Ok(ShotEval {
        fixture: spec.name.clone(),
        theme: theme.to_string(),
        width,
        mount_ms,
        paint_ms,
        total_nodes,
        invalid_rects,
        overflows,
        section_overlaps,
        card_issues,
        hero_issues,
        metadata_issues,
        public_id_issues,
        visual_issues,
        frame,
    })
}

fn main() -> Result<(), String> {
    handcash_app::theme::register_bundled_fonts();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("tokio runtime failed: {e}"))?;
    let _guard = rt.enter();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut fixture_filter: Option<String> = None;
    let mut group_name = "identity".to_string();
    let mut out_dir = PathBuf::from(".alignity/renders");
    let mut fixture_dir = PathBuf::from("tests/render/states");
    let mut group_explicit = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--fixture" if i + 1 < args.len() => {
                fixture_filter = Some(args[i + 1].clone());
                i += 2;
            }
            "--group" if i + 1 < args.len() => {
                group_name = args[i + 1].clone();
                group_explicit = true;
                i += 2;
            }
            "--out" if i + 1 < args.len() => {
                out_dir = PathBuf::from(&args[i + 1]);
                i += 2;
            }
            "--fixtures" if i + 1 < args.len() => {
                fixture_dir = PathBuf::from(&args[i + 1]);
                i += 2;
            }
            _ => i += 1,
        }
    }

    if !group_explicit {
        if let Some(ref f) = fixture_filter {
            if f.starts_with("permissions") {
                group_name = "permissions".to_string();
            } else if f.starts_with("screens") {
                group_name = "screens".to_string();
            } else if f.starts_with("ux-flows") {
                group_name = "ux-flows".to_string();
            } else if f.starts_with("onboarding") {
                group_name = "onboarding".to_string();
            }
        }
    }
    std::fs::create_dir_all(&out_dir).map_err(|e| format!("create out dir failed: {e}"))?;
    if group_name == "onboarding" {
        return run_onboarding_audit(&fixture_dir, &out_dir, fixture_filter.as_deref());
    }
    if group_name == "screens" {
        return run_screens_audit(&fixture_dir, &out_dir, fixture_filter.as_deref());
    }
    if group_name == "permissions" {
        return run_permissions_audit(&fixture_dir, &out_dir, fixture_filter.as_deref());
    }
    if group_name == "ux-flows" {
        return handcash_app::ux_simulator::run_ux_flows_visual_audit(
            &out_dir,
            fixture_filter.as_deref(),
        );
    }
    let identity_path = fixture_dir.join("identity.json");
    let raw = std::fs::read_to_string(&identity_path)
        .map_err(|e| format!("read {} failed: {e}", identity_path.display()))?;
    let file: FixtureFile =
        serde_json::from_str(&raw).map_err(|e| format!("parse identity.json failed: {e}"))?;

    let mut renderer =
        HeadlessRenderer::new().map_err(|e| format!("HeadlessRenderer::new failed: {e}"))?;

    let mut evals: Vec<ShotEval> = Vec::new();
    for spec in &file.fixtures {
        if let Some(ref f) = fixture_filter {
            if !spec.name.starts_with(f) && f != &file.group {
                continue;
            }
        }
        for theme in &file.themes {
            for &width in &file.widths {
                let ev = eval_shot(&mut renderer, spec, theme, width, file.height, &out_dir)?;
                eprintln!(
                    "[rsi] {} --{}--{}  mount={:.1}ms paint={:.1}ms nodes={} issues={}",
                    ev.fixture,
                    ev.theme,
                    ev.width,
                    ev.mount_ms,
                    ev.paint_ms,
                    ev.total_nodes,
                    ev.all_issues_count()
                );
                evals.push(ev);
            }
        }
    }

    if evals.is_empty() {
        return Err("no fixtures matched".into());
    }

    // Theme contrast cross-check: dark vs light for same (fixture, width) must differ visibly.
    let mut theme_diff_issues: Vec<String> = Vec::new();
    for a in &evals {
        if a.theme != "dark" {
            continue;
        }
        if let Some(b) = evals
            .iter()
            .find(|x| x.fixture == a.fixture && x.width == a.width && x.theme == "light")
        {
            let ratio = a.frame.diff_ratio(&b.frame, 12).unwrap_or(0.0);
            if ratio < 0.10 {
                theme_diff_issues.push(format!(
                    "{}@{}px dark vs light diff_ratio={:.3} < 0.10",
                    a.fixture, a.width, ratio
                ));
            }
        }
    }

    let avg_mount_ms = evals.iter().map(|e| e.mount_ms).sum::<f64>() / evals.len() as f64;
    let avg_paint_ms = evals.iter().map(|e| e.paint_ms).sum::<f64>() / evals.len() as f64;
    let total_overflows: usize = evals.iter().map(|e| e.overflows.len()).sum();
    let total_invalid: usize = evals.iter().map(|e| e.invalid_rects).sum();
    let total_section_overlaps: usize = evals.iter().map(|e| e.section_overlaps.len()).sum();
    let card_issues: Vec<String> = evals
        .iter()
        .flat_map(|e| e.card_issues.iter().map(|m| format!("{}({}/{}): {m}", e.fixture, e.theme, e.width)))
        .collect();
    let hero_issues: Vec<String> = evals
        .iter()
        .flat_map(|e| e.hero_issues.iter().map(|m| format!("{}({}/{}): {m}", e.fixture, e.theme, e.width)))
        .collect();
    let metadata_issues: Vec<String> = evals
        .iter()
        .flat_map(|e| e.metadata_issues.iter().map(|m| format!("{}({}/{}): {m}", e.fixture, e.theme, e.width)))
        .collect();
    let public_id_issues: Vec<String> = evals
        .iter()
        .flat_map(|e| e.public_id_issues.iter().map(|m| format!("{}({}/{}): {m}", e.fixture, e.theme, e.width)))
        .collect();
    let visual_issues: Vec<String> = evals
        .iter()
        .flat_map(|e| e.visual_issues.iter().map(|m| format!("{}({}/{}): {m}", e.fixture, e.theme, e.width)))
        .chain(theme_diff_issues.into_iter())
        .collect();

    let ratchets_spec: Vec<(&str, &str, i32, bool, String)> = vec![
        (
            "identity_cards_deck",
            "Identity cards deck (ID-1 ratio, non-squeezed, parts visible)",
            20,
            card_issues.is_empty(),
            if card_issues.is_empty() {
                format!("20/20 — all {} shots pass", evals.len())
            } else {
                format!("0/20 — {} issue(s): {}", card_issues.len(), card_issues.iter().take(3).cloned().collect::<Vec<_>>().join("; "))
            },
        ),
        (
            "identity_hero_qr_and_handle",
            "Identity hero (112px QR plate + identity-meta non-overlap, no separate handle-ipt section)",
            20,
            hero_issues.is_empty(),
            if hero_issues.is_empty() {
                format!("20/20 — all {} shots pass", evals.len())
            } else {
                format!("0/20 — {} issue(s): {}", hero_issues.len(), hero_issues.iter().take(3).cloned().collect::<Vec<_>>().join("; "))
            },
        ),
        (
            "identity_metadata_fields",
            "Identity metadata fields (Network & Profile ID layout)",
            10,
            metadata_issues.is_empty(),
            if metadata_issues.is_empty() {
                format!("10/10 — all {} shots pass", evals.len())
            } else {
                format!("0/10 — {} issue(s): {}", metadata_issues.len(), metadata_issues.iter().take(3).cloned().collect::<Vec<_>>().join("; "))
            },
        ),
        (
            "public_identities_statechart",
            "Public identities statechart (browsing/composing/importing + row layout)",
            20,
            public_id_issues.is_empty(),
            if public_id_issues.is_empty() {
                format!("20/20 — all {} shots pass", evals.len())
            } else {
                format!("0/20 — {} issue(s): {}", public_id_issues.len(), public_id_issues.iter().take(3).cloned().collect::<Vec<_>>().join("; "))
            },
        ),
        (
            "theme_and_visual_contrast",
            "Dark & Light theme rendering + non-blank contrast",
            15,
            visual_issues.is_empty(),
            if visual_issues.is_empty() {
                format!("15/15 — dark & light verified across {} shots", evals.len())
            } else {
                format!("0/15 — {} issue(s): {}", visual_issues.len(), visual_issues.iter().take(3).cloned().collect::<Vec<_>>().join("; "))
            },
        ),
        (
            "layout_and_perf_hygiene",
            "Zero layout overflows, zero section overlaps, fast mount/paint",
            15,
            total_overflows == 0
                && total_invalid == 0
                && total_section_overlaps == 0
                && avg_mount_ms < 500.0
                && avg_paint_ms < 150.0,
            format!(
                "{}/15 — overflows={} invalid={} section_overlaps={} mount={:.1}ms paint={:.1}ms",
                if total_overflows == 0
                    && total_invalid == 0
                    && total_section_overlaps == 0
                    && avg_mount_ms < 500.0
                    && avg_paint_ms < 150.0
                {
                    15
                } else {
                    0
                },
                total_overflows,
                total_invalid,
                total_section_overlaps,
                avg_mount_ms,
                avg_paint_ms
            ),
        ),
    ];

    let score: i32 = ratchets_spec
        .iter()
        .filter(|r| r.3)
        .map(|r| r.2)
        .sum();
    let all_passed = ratchets_spec.iter().all(|r| r.3);

    // Read prior iteration counter if scorecard already exists.
    let scorecard_path = out_dir.join("scorecard.json");
    let prev_iter = std::fs::read_to_string(&scorecard_path)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.get("iteration").and_then(Value::as_u64))
        .unwrap_or(0);
    let iteration = prev_iter + 1;

    // Per-fixture summary map
    let mut by_fixture: BTreeMap<String, Vec<&ShotEval>> = BTreeMap::new();
    for ev in &evals {
        by_fixture.entry(ev.fixture.clone()).or_default().push(ev);
    }
    let mut fixtures_map = Map::new();
    for (fname, shots) in by_fixture {
        let f_mount = shots.iter().map(|s| s.mount_ms).sum::<f64>() / shots.len() as f64;
        let f_paint = shots.iter().map(|s| s.paint_ms).sum::<f64>() / shots.len() as f64;
        let f_overflows: usize = shots.iter().map(|s| s.overflows.len()).sum();
        let f_issues: usize = shots.iter().map(|s| s.all_issues_count()).sum();
        let f_nodes = shots.first().map(|s| s.total_nodes).unwrap_or(0);
        fixtures_map.insert(
            fname,
            json!({
                "status": if f_issues == 0 { "pass" } else { "fail" },
                "metrics": [
                    { "id": "mount_ms", "label": "Mount", "value": (f_mount * 100.0).round() / 100.0, "unit": "ms", "status": if f_mount < 500.0 { "pass" } else { "warn" } },
                    { "id": "paint_ms", "label": "Paint", "value": (f_paint * 100.0).round() / 100.0, "unit": "ms", "status": if f_paint < 150.0 { "pass" } else { "warn" } },
                    { "id": "nodes", "label": "DOM Nodes", "value": f_nodes, "status": "pass" },
                    { "id": "overflows", "label": "Overflows", "value": f_overflows, "status": if f_overflows == 0 { "pass" } else { "fail" } },
                    { "id": "issues", "label": "Oracle Issues", "value": f_issues, "status": if f_issues == 0 { "pass" } else { "fail" } },
                ],
                "diffs": []
            }),
        );
    }

    let ratchets_json: Vec<Value> = ratchets_spec
        .iter()
        .map(|(id, label, _, passed, detail)| {
            json!({
                "id": id,
                "label": label,
                "passed": passed,
                "detail": detail,
            })
        })
        .collect();

    let scorecard = json!({
        "status": if all_passed { "pass" } else { "fail" },
        "score": score,
        "scoreUnit": "/100",
        "iteration": iteration,
        "updatedAt": format!("{}", SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()),
        "summary": format!("HandCash Identity RSI Iteration {iteration} — {score}/100 ({} shots, {total_overflows} overflows)", evals.len()),
        "metrics": [
            { "id": "shots_rendered", "label": "Shots Rendered", "value": evals.len(), "status": "pass" },
            { "id": "avg_mount_ms", "label": "Avg Mount", "value": (avg_mount_ms * 100.0).round() / 100.0, "unit": "ms", "target": 500.0, "status": if avg_mount_ms < 500.0 { "pass" } else { "warn" } },
            { "id": "avg_paint_scene_ms", "label": "Avg Paint Scene", "value": (avg_paint_ms * 100.0).round() / 100.0, "unit": "ms", "target": 150.0, "status": if avg_paint_ms < 150.0 { "pass" } else { "warn" } },
            { "id": "layout_overflows", "label": "Layout Overflows", "value": total_overflows, "target": 0, "status": if total_overflows == 0 { "pass" } else { "fail" } },
            { "id": "section_overlaps", "label": "Section Overlaps", "value": total_section_overlaps, "target": 0, "status": if total_section_overlaps == 0 { "pass" } else { "fail" } },
        ],
        "ratchets": ratchets_json,
        "diffs": [],
        "fixtures": fixtures_map,
    });

    std::fs::write(&scorecard_path, serde_json::to_string_pretty(&scorecard).unwrap())
        .map_err(|e| format!("write scorecard.json failed: {e}"))?;

    eprintln!("[rsi] scorecard: {score}/100 ({})", if all_passed { "PASS" } else { "FAIL" });
    for (id, _, _, passed, detail) in &ratchets_spec {
        eprintln!("  [{}] {id}: {detail}", if *passed { "PASS" } else { "FAIL" });
    }

    Ok(())
}

// ─────────────────────────────────────────────────────────────────────────────
// Full-app non-Identity screens RSI visual & layout audit (`--group screens`)
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
struct ScreensFixtureFile {
    group: String,
    themes: Vec<String>,
    widths: Vec<u32>,
    #[serde(default = "default_height")]
    height: u32,
    fixtures: Vec<ScreenFixtureSpec>,
}

#[derive(Debug, Deserialize)]
struct ScreenFixtureSpec {
    name: String,
    about: String,
    vault: String,
    #[serde(default)]
    steps: Vec<NavStepSpec>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct NavStepSpec {
    click_tab: Option<String>,
    click_text: Option<String>,
    click_class: Option<String>,
    click_title: Option<String>,
}

fn is_ignorable_self(session: &AeonNativeSession, id: NodeId) -> bool {
    let Some(n) = session.tree.get(id) else { return true; };
    if n.attr("aria-hidden") == Some("true") {
        return true;
    }
    let cls = n.attr("class").unwrap_or("");
    for tok in cls.split_whitespace() {
        if matches!(
            tok,
            "sr-only"
                | "status-pill-sizer"
                | "wallet-nav-titlebar-label-sizer"
                | "auth-mesh"
                | "auth-mesh-canvas"
        ) {
            return true;
        }
    }
    matches!(n.tag(), Some("style" | "link" | "script" | "canvas"))
}

fn is_ignorable_node(session: &AeonNativeSession, id: NodeId) -> bool {
    if is_ignorable_self(session, id) {
        return true;
    }
    session
        .tree
        .ancestors(id)
        .into_iter()
        .any(|anc| is_ignorable_self(session, anc))
}

fn node_label(session: &AeonNativeSession, id: NodeId) -> String {
    let Some(n) = session.tree.get(id) else { return format!("{id:?}"); };
    let tag = n.tag().unwrap_or("text");
    let cls = n.attr("class").unwrap_or("");
    let short_cls = cls.split_whitespace().take(2).collect::<Vec<_>>().join(".");
    let txt = n.text().map(|t| t.trim()).filter(|t| !t.is_empty());
    if let Some(t) = txt {
        let clip: String = t.chars().take(24).collect();
        format!("text('{clip}')")
    } else if !short_cls.is_empty() {
        format!("{tag}.{short_cls}")
    } else {
        tag.to_string()
    }
}

fn find_visible_tab(session: &AeonNativeSession, title: &str) -> Option<NodeId> {
    session
        .tree
        .nodes
        .iter()
        .flatten()
        .find(|n| {
            n.tag() == Some("button")
                && n.attr("role") == Some("tab")
                && n.attr("title") == Some(title)
                && node_rect(session, n.id).is_some_and(|r| r.w > 10.0 && r.h > 10.0)
        })
        .map(|n| n.id)
}

fn find_visible_button_by_text(session: &AeonNativeSession, label: &str) -> Option<NodeId> {
    session
        .tree
        .nodes
        .iter()
        .flatten()
        .find(|n| {
            n.tag() == Some("button")
                && node_rect(session, n.id).is_some_and(|r| r.w > 8.0 && r.h > 8.0)
                && session.tree.nodes.iter().flatten().any(|t| {
                    t.text()
                        .map(str::trim)
                        .is_some_and(|s| s.eq_ignore_ascii_case(label))
                        && session.tree.ancestors(t.id).contains(&n.id)
                })
        })
        .map(|n| n.id)
}

fn find_visible_by_class(session: &AeonNativeSession, cls: &str) -> Option<NodeId> {
    find_all_class(session, cls)
        .into_iter()
        .find(|&id| node_rect(session, id).is_some_and(|r| r.w > 8.0 && r.h > 8.0))
}

fn find_visible_by_title(session: &AeonNativeSession, title: &str) -> Option<NodeId> {
    session
        .tree
        .nodes
        .iter()
        .flatten()
        .find(|n| {
            n.attr("title") == Some(title)
                && node_rect(session, n.id).is_some_and(|r| r.w > 8.0 && r.h > 8.0)
        })
        .map(|n| n.id)
}

fn frame_luma_spread_in_rect(frame: &RenderedFrame, r: RectBox) -> Option<(f32, f32)> {
    let x0 = (r.x.max(0.0).floor() as u32).min(frame.width);
    let y0 = (r.y.max(0.0).floor() as u32).min(frame.height);
    let x1 = (r.right().ceil() as u32).min(frame.width);
    let y1 = (r.bottom().ceil() as u32).min(frame.height);
    if x1 <= x0 + 2 || y1 <= y0 + 2 {
        return None;
    }
    let mut min_l = 255.0f32;
    let mut max_l = 0.0f32;
    for y in y0..y1 {
        for x in x0..x1 {
            if let Some([r, g, b, _]) = frame.pixel(x, y) {
                let l = 0.2126 * r as f32 + 0.7152 * g as f32 + 0.0722 * b as f32;
                if l < min_l { min_l = l; }
                if l > max_l { max_l = l; }
            }
        }
    }
    Some((min_l, max_l))
}

#[allow(dead_code)]
struct ScreenShotEval {
    fixture: String,
    theme: String,
    width: u32,
    mount_ms: f64,
    paint_ms: f64,
    total_nodes: usize,
    nav_errors: Vec<String>,
    overflows: Vec<String>,
    clipping: Vec<String>,
    overlaps: Vec<String>,
    collapsed: Vec<String>,
    occlusions: Vec<String>,
    misalignments: Vec<String>,
    visual_issues: Vec<String>,
    component_issues: Vec<String>,
    frame: RenderedFrame,
}

impl ScreenShotEval {
    fn total_issues(&self) -> usize {
        self.nav_errors.len()
            + self.overflows.len()
            + self.clipping.len()
            + self.overlaps.len()
            + self.collapsed.len()
            + self.occlusions.len()
            + self.misalignments.len()
            + self.visual_issues.len()
            + self.component_issues.len()
    }
}

fn run_screens_audit(
    fixture_dir: &Path,
    out_dir: &Path,
    fixture_filter: Option<&str>,
) -> Result<(), String> {
    let path = fixture_dir.join("screens.json");
    let raw = std::fs::read_to_string(&path)
        .map_err(|e| format!("read {} failed: {e}", path.display()))?;
    let file: ScreensFixtureFile =
        serde_json::from_str(&raw).map_err(|e| format!("parse screens.json failed: {e}"))?;

    let mut renderer =
        HeadlessRenderer::new().map_err(|e| format!("HeadlessRenderer::new failed: {e}"))?;

    let mut evals: Vec<ScreenShotEval> = Vec::new();
    for spec in &file.fixtures {
        if let Some(f) = fixture_filter {
            if !spec.name.starts_with(f) && f != file.group {
                continue;
            }
        }
        for theme in &file.themes {
            for &width in &file.widths {
                let ev = eval_screen_shot(&mut renderer, spec, theme, width, file.height, out_dir)?;
                eprintln!(
                    "[rsi-screens] {} --{}--{}  nodes={} nav={} ovf={} clip={} ovlp={} coll={} occl={} align={} vis={}",
                    ev.fixture,
                    ev.theme,
                    ev.width,
                    ev.total_nodes,
                    ev.nav_errors.len(),
                    ev.overflows.len(),
                    ev.clipping.len(),
                    ev.overlaps.len(),
                    ev.collapsed.len(),
                    ev.occlusions.len(),
                    ev.misalignments.len(),
                    ev.visual_issues.len(),
                );
                evals.push(ev);
            }
        }
    }

    if evals.is_empty() {
        return Err("no screen fixtures matched".into());
    }

    // Theme contrast cross-check
    let mut theme_diff_issues: Vec<String> = Vec::new();
    for a in &evals {
        if a.theme != "dark" { continue; }
        if let Some(b) = evals.iter().find(|x| x.fixture == a.fixture && x.width == a.width && x.theme == "light") {
            let ratio = a.frame.diff_ratio(&b.frame, 12).unwrap_or(0.0);
            if ratio < 0.10 {
                theme_diff_issues.push(format!("{}@{}px dark vs light diff_ratio={:.3} < 0.10", a.fixture, a.width, ratio));
            }
        }
    }

    let mut fixtures_map = Map::new();
    let mut by_fixture: BTreeMap<String, Vec<&ScreenShotEval>> = BTreeMap::new();
    for ev in &evals {
        by_fixture.entry(ev.fixture.clone()).or_default().push(ev);
    }
    for (fname, shots) in by_fixture {
        let total_issues: usize = shots.iter().map(|s| s.total_issues()).sum();
        let details: Vec<Value> = shots.iter().map(|s| json!({
            "theme": s.theme,
            "width": s.width,
            "nav_errors": s.nav_errors,
            "overflows": s.overflows,
            "clipping": s.clipping,
            "overlaps": s.overlaps,
            "collapsed": s.collapsed,
            "occlusions": s.occlusions,
            "misalignments": s.misalignments,
            "visual_issues": s.visual_issues,
            "component_issues": s.component_issues,
        })).collect();
        fixtures_map.insert(fname, json!({
            "status": if total_issues == 0 { "pass" } else { "fail" },
            "total_issues": total_issues,
            "shots": details,
        }));
    }

    let scorecard = json!({
        "group": "screens",
        "shots_rendered": evals.len(),
        "theme_diff_issues": theme_diff_issues,
        "fixtures": fixtures_map,
    });
    let scorecard_path = out_dir.join("scorecard.json");
    std::fs::write(&scorecard_path, serde_json::to_string_pretty(&scorecard).unwrap())
        .map_err(|e| format!("write scorecard.json failed: {e}"))?;
    eprintln!("[rsi-screens] wrote {} ({} shots)", scorecard_path.display(), evals.len());
    Ok(())
}

fn eval_screen_shot(
    renderer: &mut HeadlessRenderer,
    spec: &ScreenFixtureSpec,
    theme: &str,
    width: u32,
    height: u32,
    out_dir: &Path,
) -> Result<ScreenShotEval, String> {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let safe_name = spec.name.replace('/', "--");
    let temp_dir = std::env::temp_dir().join(format!("hc-rsi-scr-{safe_name}-{theme}-{width}-{}-{nanos}", std::process::id()));
    let svc = AppServices::open_in(temp_dir.clone(), false)?;

    match spec.vault.as_str() {
        "unlocked" => {
            let (summary, _phrase) = svc.create_vault("alice", "rsi-fixture-pass", "main")?;
            let key = format!(
                "handcash.brc100.claimedHandle:wallet:{}:{}:{}",
                summary.chain,
                summary.account_index,
                summary.identity_key.to_ascii_lowercase()
            );
            let payload = json!({
                "handle": "alice",
                "display": "$alice",
                "identityKey": summary.identity_key,
            });
            svc.durable.set(&key, &payload.to_string(), false);
            let _ = svc.add_friend("$bob", Some("Bob Builder"));
            let _ = svc.add_friend("$carol", Some("Carol Designer"));
            let _ = svc.save_public_identity_profile(
                &summary,
                &summary.identity_key,
                "Alice Builder",
                "Self-custodial BRC-100 wallet.",
                None,
            );
            if spec.name == "screens/developer-keys" {
                let _ = handcash_app::dev_keys::generate_dev_key(&svc);
            }
        }
        "locked" => {
            let (_summary, _phrase) = svc.create_vault("alice", "rsi-fixture-pass", "main")?;
            svc.lock();
        }
        _ => {}
    }

    let dark = theme == "dark";
    svc.save_appearance(if dark { AppearancePreference::Dark } else { AppearancePreference::Light });
    let t_mount = Instant::now();
    let dom = VirtualDom::new(HandCashApp);
    dom.provide_root_context(Arc::clone(&svc));
    let mut session = AeonNativeSession::from_virtual_dom(dom, width as f32, height as f32);
    let mount_ms = t_mount.elapsed().as_secs_f64() * 1000.0;

    let mut nav_errors: Vec<String> = Vec::new();
    for step in &spec.steps {
        let target = if let Some(ref tab) = step.click_tab {
            find_visible_tab(&session, tab).ok_or_else(|| format!("missing visible tab '{tab}'"))
        } else if let Some(ref txt) = step.click_text {
            find_visible_button_by_text(&session, txt).ok_or_else(|| format!("missing visible button text '{txt}'"))
        } else if let Some(ref cls) = step.click_class {
            find_visible_by_class(&session, cls).ok_or_else(|| format!("missing visible class '.{cls}'"))
        } else if let Some(ref title) = step.click_title {
            find_visible_by_title(&session, title).ok_or_else(|| format!("missing visible title '{title}'"))
        } else {
            Err("empty step".into())
        };
        match target {
            Ok(id) => {
                if let Err(e) = click_node(&mut session, id, height as f32) {
                    nav_errors.push(e);
                }
            }
            Err(e) => nav_errors.push(e),
        }
    }

    let t_paint = Instant::now();
    let _ = session.paint_scene();
    let paint_ms = t_paint.elapsed().as_secs_f64() * 1000.0;
    let painted_images = session.painted_images().to_vec();

    let frame = renderer
        .render_session(&mut session, HeadlessRenderOptions::default())
        .map_err(|e| format!("headless render failed: {e}"))?;

    let base_name = format!("{safe_name}--{theme}--{width}");
    let png_path = out_dir.join(format!("{base_name}.png"));
    frame.save_png(&png_path).map_err(|e| format!("save_png failed: {e}"))?;

    let total_nodes = session.tree.nodes.iter().flatten().count();
    let mut overflows: Vec<String> = Vec::new();
    let mut clipping: Vec<String> = Vec::new();
    let mut overlaps: Vec<String> = Vec::new();
    let mut collapsed: Vec<String> = Vec::new();
    let mut occlusions: Vec<String> = Vec::new();
    let mut misalignments: Vec<String> = Vec::new();
    let mut visual_issues: Vec<String> = Vec::new();
    let mut component_issues: Vec<String> = Vec::new();

    // Detect if a floating dropdown overlay is intentionally open
    let dropdown_ids: Vec<NodeId> = session.tree.nodes.iter().flatten().filter(|n| {
        let id_match = matches!(
            n.attr("id"),
            Some("wallet-account-dropdown" | "fiat-currency-dropdown" | "settings-fiat-dropdown" | "identity-more-dropdown")
        );
        let cls_match = n.attr("class").unwrap_or("").split_whitespace().any(|c| c == "wallet-account-dropdown");
        id_match || cls_match
    }).map(|n| n.id).collect();

    // 1. Horizontal viewport overflow + collapsed controls + broken images
    for node in session.tree.nodes.iter().flatten() {
        if is_ignorable_node(&session, node.id) { continue; }
        let Some(rect) = node_rect(&session, node.id) else { continue; };
        if node.tag().is_none() && rect.is_valid() && rect.w < 1.0 {
            if let Some(txt) = node.text().map(str::trim).filter(|t| !t.is_empty()) {
                let parent_visible = node.parent.and_then(|pid| node_rect(&session, pid)).is_some_and(|pr| pr.w >= 20.0 && pr.h >= 8.0)
                    && !session.tree.ancestors(node.id).into_iter().any(|anc| {
                        let Some(an) = session.tree.get(anc) else { return false; };
                        an.attr("aria-hidden") == Some("true")
                            || an.attr("hidden").is_some()
                            || an.attr("class").is_some_and(|c| c.split_whitespace().any(|tok| matches!(tok, "sr-only" | "visually-hidden")))
                            || node_rect(&session, anc).is_some_and(|ar| ar.w < 1.0 || ar.h < 1.0)
                    });
                if parent_visible && collapsed.len() < 15 {
                    let preview: String = txt.chars().take(32).collect();
                    collapsed.push(format!("zero-width text {preview:?} ({:.1}x{:.1})", rect.w, rect.h));
                }
            }
        }
        if !rect.is_valid() || rect.w <= 0.0 || rect.h <= 0.0 { continue; }

        let in_h_scroller = session.tree.ancestors(node.id).into_iter().any(|anc| {
            session.tree.get(anc).is_some_and(|n| {
                n.scroll.max_scroll_x() > 0.0
                    || n.attr("data-aeon-scope") == Some("text-overflow")
                    || n.attr("data-aeon-part") == Some("viewport")
                    || n.attr("class").is_some_and(|c| {
                        c.split_whitespace().any(|tok| matches!(tok, "ticker-track" | "ticker-marquee" | "ticker-viewport" | "id-deck" | "wallet-ticker-strip" | "text-overflow-carousel"))
                    })
            })
        });
        if !in_h_scroller && (rect.right() > width as f32 + 2.0 || rect.x < -2.0) {
            if overflows.len() < 20 {
                overflows.push(format!(
                    "{} rect=({:.1},{:.1},{:.1}x{:.1}) outside 0..{width}",
                    node_label(&session, node.id), rect.x, rect.y, rect.w, rect.h
                ));
            }
        }

        if matches!(node.tag(), Some("button" | "input" | "textarea")) {
            let is_carousel_dot = node.tag() == Some("button")
                && session.tree.ancestors(node.id).into_iter().any(|anc| {
                    session.tree.get(anc).is_some_and(|n| {
                        n.attr("class").is_some_and(|c| {
                            c.split_whitespace().any(|tok| tok == "bsv-carousel-dots")
                        })
                    })
                });
            let min_dim = if is_carousel_dot { 3.0 } else { 12.0 };
            if rect.w < min_dim || rect.h < min_dim {
                if collapsed.len() < 15 {
                    collapsed.push(format!("{} tiny {:.1}x{:.1}", node_label(&session, node.id), rect.w, rect.h));
                }
            }
        }
        if node.tag() == Some("img") {
            let clipped_offscreen = rect.bottom() <= 0.0
                || rect.y >= height as f32
                || session.tree.ancestors(node.id).into_iter().any(|anc| {
                    let Some(an) = session.tree.get(anc) else { return false; };
                    if an.scroll.max_scroll_y() <= 0.5 && an.scroll.max_scroll_x() <= 0.5 {
                        return false;
                    }
                    node_rect(&session, anc).is_some_and(|ar| {
                        rect.bottom() <= ar.y + 1.0
                            || rect.y >= ar.bottom() - 1.0
                            || rect.right() <= ar.x + 1.0
                            || rect.x >= ar.right() - 1.0
                    })
                });
            if !clipped_offscreen && !painted_images.iter().any(|(nid, _, _)| *nid == node.id) {
                collapsed.push(format!("{} unpainted img ({:.1}x{:.1})", node_label(&session, node.id), rect.w, rect.h));
            }
        }
    }

    // 2. Parent clipping, sibling overlaps, and row alignment
    for parent in session.tree.nodes.iter().flatten() {
        if is_ignorable_node(&session, parent.id) { continue; }
        let Some(pr) = node_rect(&session, parent.id) else { continue; };
        if pr.w <= 1.0 || pr.h <= 1.0 { continue; }
        let pcls = parent.attr("class").unwrap_or("");
        let p_is_scroller = parent.scroll.max_scroll_x() > 0.0 || parent.scroll.max_scroll_y() > 0.0;
        let p_is_popover_host = pcls.split_whitespace().any(|tok| matches!(
            tok,
            "wallet-account-menu" | "fiat-currency-menu" | "wallet-hero" | "wallet-hero-head" | "dashboard" | "dashboard-main" | "app-shell" | "wallet-nav-stage" | "ticker-track" | "ticker-marquee" | "ticker-viewport" | "status-pill" | "wallet-nav-titlebar-label" | "text-overflow-carousel"
        ));

        let children: Vec<(NodeId, RectBox)> = parent.children.iter().filter_map(|&cid| {
            if is_ignorable_node(&session, cid) { return None; }
            if dropdown_ids.contains(&cid) { return None; }
            let cr = node_rect(&session, cid)?;
            if cr.w > 1.5 && cr.h > 1.5 { Some((cid, cr)) } else { None }
        }).collect();

        // Parent clipping check (child escapes non-scrolling card/button/row)
        if !p_is_scroller && !p_is_popover_host && (parent.tag() == Some("button") || pcls.split_whitespace().any(|tok| matches!(
            tok,
            "panel" | "settings-row" | "friend-row" | "app-row" | "activity-row" | "wallet-nav-titlebar-pill" | "wallet-account-dropdown" | "fiat-currency-dropdown" | "auth-screen" | "actions" | "wallet-actions"
        ))) {
            for &(cid, cr) in &children {
                if cr.right() > pr.right() + 4.0 || cr.x < pr.x - 4.0 || cr.bottom() > pr.bottom() + 4.0 || cr.y < pr.y - 4.0 {
                    if clipping.len() < 20 {
                        clipping.push(format!(
                            "{} ({:.1},{:.1},{:.1}x{:.1}) escapes {} ({:.1},{:.1},{:.1}x{:.1})",
                            node_label(&session, cid), cr.x, cr.y, cr.w, cr.h,
                            node_label(&session, parent.id), pr.x, pr.y, pr.w, pr.h
                        ));
                    }
                }
            }
        }

        // Sibling overlap check
        let skip_overlap = pcls.split_whitespace().any(|tok| matches!(
            tok,
            "status-pill" | "wallet-nav-titlebar-label" | "auth-shell" | "text-overflow-carousel" | "ticker-track" | "ticker-marquee" | "password-field"
        ));
        let is_swap_pair = parent.attr("data-aeon-part") == Some("pair");
        if !skip_overlap && children.len() >= 2 && children.len() <= 24 {
            for i in 0..children.len() {
                for j in (i + 1)..children.len() {
                    let (a_id, a) = children[i];
                    let (b_id, b) = children[j];
                    if is_swap_pair
                        && (session.tree.get(a_id).and_then(|n| n.attr("data-aeon-part")) == Some("flip")
                            || session.tree.get(b_id).and_then(|n| n.attr("data-aeon-part")) == Some("flip"))
                    {
                        continue;
                    }
                    let ox = a.right().min(b.right()) - a.x.max(b.x);
                    let oy = a.bottom().min(b.bottom()) - a.y.max(b.y);
                    if ox > 3.0 && oy > 3.0 {
                        if overlaps.len() < 20 {
                            overlaps.push(format!(
                                "in {}: {} overlaps {} by {:.1}x{:.1}px",
                                node_label(&session, parent.id),
                                node_label(&session, a_id),
                                node_label(&session, b_id),
                                ox, oy
                            ));
                        }
                    }
                }
            }
        }

        // Horizontal row vertical-center alignment check
        let is_row = pcls.split_whitespace().any(|tok| matches!(
            tok,
            "connected-panel-head" | "wallet-hero-head" | "wallet-hero-identity-row" | "settings-row" | "friend-row" | "app-row" | "activity-row" | "actions" | "wallet-actions" | "wallet-nav-titlebar-pill"
        ));
        if is_row && children.len() >= 2 {
            for w in children.windows(2) {
                let (a_id, a) = w[0];
                let (b_id, b) = w[1];
                // Only check side-by-side siblings (not wrapped onto separate rows)
                let side_by_side = (a.right() <= b.x + 6.0 || b.right() <= a.x + 6.0)
                    && a.y < b.bottom() && b.y < a.bottom();
                if side_by_side && (a.h - b.h).abs() < 16.0 {
                    let mid_a = a.y + a.h / 2.0;
                    let mid_b = b.y + b.h / 2.0;
                    if (mid_a - mid_b).abs() > 6.5 {
                        if misalignments.len() < 15 {
                            misalignments.push(format!(
                                "in {}: {} (midY={:.1}) vs {} (midY={:.1}) delta={:.1}px",
                                node_label(&session, parent.id),
                                node_label(&session, a_id), mid_a,
                                node_label(&session, b_id), mid_b,
                                (mid_a - mid_b).abs()
                            ));
                        }
                    }
                }
            }
        }
    }

    // 2b. Global painted-text overlap & phantom text_layout check
    {
        let mut painted_texts: Vec<(NodeId, RectBox, String)> = Vec::new();
        for node in session.tree.nodes.iter().flatten() {
            // Flag any non-text, non-input element that retained a stale text_layout
            if node.text().is_none() && !node.is_text_input() && session.layout.text_layouts.contains_key(&node.id) {
                if overlaps.len() < 20 {
                    overlaps.push(format!(
                        "phantom text_layout on non-text node {}",
                        node_label(&session, node.id)
                    ));
                }
            }
            let Some(raw_text) = node.text() else { continue; };
            let trimmed = raw_text.trim();
            if trimmed.is_empty() { continue; }
            if session.tree.ancestors(node.id).into_iter().any(|anc| {
                session.tree.get(anc).is_some_and(|n| matches!(n.tag(), Some("style" | "script" | "head" | "meta" | "link")))
            }) {
                continue;
            }
            let Some(mut r) = node_rect(&session, node.id) else { continue; };
            if !r.is_valid() || r.w <= 1.0 || r.h <= 1.0 { continue; }
            let mut visible = true;
            let mut cur = Some(node.id);
            while let Some(cid) = cur {
                if let Some(comp) = session.layout.get(cid) {
                    if comp.style.display == aeon_native::style::Display::None
                        || comp.style.visibility_hidden
                        || comp.style.opacity <= 0.0
                    {
                        visible = false;
                        break;
                    }
                    if cid != node.id
                        && (comp.style.overflow_x != aeon_native::style::Overflow::Visible
                            || comp.style.overflow_y != aeon_native::style::Overflow::Visible)
                    {
                        if let Some(cr) = node_rect(&session, cid) {
                            let x0 = r.x.max(cr.x);
                            let y0 = r.y.max(cr.y);
                            let x1 = r.right().min(cr.right());
                            let y1 = r.bottom().min(cr.bottom());
                            r = RectBox { x: x0, y: y0, w: (x1 - x0).max(0.0), h: (y1 - y0).max(0.0) };
                            if r.w <= 1.0 || r.h <= 1.0 {
                                visible = false;
                                break;
                            }
                        }
                    }
                }
                cur = session.tree.get(cid).and_then(|n| n.parent);
            }
            if !visible { continue; }
            if dropdown_ids.iter().any(|&did| node.id == did || session.tree.ancestors(node.id).contains(&did)) {
                continue;
            }
            painted_texts.push((node.id, r, trimmed.to_string()));
        }
        for i in 0..painted_texts.len() {
            for j in (i + 1)..painted_texts.len() {
                let (a_id, a, ref a_txt) = painted_texts[i];
                let (b_id, b, ref b_txt) = painted_texts[j];
                let ox = a.right().min(b.right()) - a.x.max(b.x);
                let oy = a.bottom().min(b.bottom()) - a.y.max(b.y);
                if ox > 3.0 && oy > 3.0 {
                    let pa = session.tree.get(a_id).and_then(|n| n.parent).map(|p| node_label(&session, p)).unwrap_or_default();
                    let pb = session.tree.get(b_id).and_then(|n| n.parent).map(|p| node_label(&session, p)).unwrap_or_default();
                    if overlaps.len() < 20 {
                        overlaps.push(format!(
                            "text overlap: {pa}({a_txt:?} {:.1},{:.1},{:.1}x{:.1}) vs {pb}({b_txt:?} {:.1},{:.1},{:.1}x{:.1}) by {:.1}x{:.1}px",
                            a.x, a.y, a.w, a.h, b.x, b.y, b.w, b.h, ox, oy
                        ));
                    }
                }
            }
        }
    }

    // 3. Scroll-clipped hit-test occlusion on visible interactive controls
    let clip_rect_for = |session: &AeonNativeSession, nid: NodeId| -> RectBox {
        let mut clip = RectBox { x: 0.0, y: 0.0, w: width as f32, h: height as f32 };
        for anc in session.tree.ancestors(nid) {
            let Some(an) = session.tree.get(anc) else { continue; };
            let acls = an.attr("class").unwrap_or("");
            let clips_children = an.scroll.max_scroll_x() > 0.0
                || an.scroll.max_scroll_y() > 0.0
                || acls.split_whitespace().any(|t| matches!(
                    t,
                    "fiat-currency-dropdown" | "wallet-account-dropdown" | "wallet-nav-stage" | "nav-section-scroll-body" | "nav-child-body" | "settings-scroll"
                ));
            if clips_children {
                if let Some(ar) = node_rect(session, anc) {
                    let x0 = clip.x.max(ar.x);
                    let y0 = clip.y.max(ar.y);
                    let x1 = clip.right().min(ar.right());
                    let y1 = clip.bottom().min(ar.bottom());
                    clip = RectBox { x: x0, y: y0, w: (x1 - x0).max(0.0), h: (y1 - y0).max(0.0) };
                }
            }
        }
        clip
    };

    for node in session.tree.nodes.iter().flatten() {
        if !matches!(node.tag(), Some("button" | "input")) { continue; }
        if is_ignorable_node(&session, node.id) || node.attr("disabled").is_some() { continue; }
        if !dropdown_ids.is_empty() && !session.tree.ancestors(node.id).iter().any(|a| dropdown_ids.contains(a)) {
            continue;
        }
        let Some(r) = node_rect(&session, node.id) else { continue; };
        if r.w < 10.0 || r.h < 10.0 { continue; }
        let clip = clip_rect_for(&session, node.id);
        let (cx, cy) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
        if cx < clip.x + 2.0 || cx > clip.right() - 2.0 || cy < clip.y + 2.0 || cy > clip.bottom() - 2.0 {
            continue;
        }
        if let Some(hit) = session.hit_test(cx, cy) {
            if hit != node.id && !session.tree.ancestors(hit).contains(&node.id) {
                if occlusions.len() < 15 {
                    occlusions.push(format!(
                        "{} at ({:.0},{:.0}) covered by {}",
                        node_label(&session, node.id), cx, cy, node_label(&session, hit)
                    ));
                }
            }
        }
    }

    // 3b. Deep component-level polish checks (icon centering, text fit, dropdown bounds, QR, hero buttons, titlebar, bottom nav)
    // (a) Icon centering and full-height proportions in square/icon-only chrome buttons
    for cls in ["wallet-nav-chrome-btn", "titlebar-action-btn", "wallet-hero-identity-copy", "password-field-toggle"] {
        for bid in find_all_class(&session, cls) {
            let Some(br) = node_rect(&session, bid) else { continue; };
            if br.w < 14.0 || br.h < 14.0 { continue; }
            if cls == "wallet-nav-chrome-btn" {
                if let Some(pill_id) = session.tree.ancestors(bid).into_iter().find(|&aid| {
                    session.tree.get(aid).and_then(|n| n.attr("class")).is_some_and(|c| c.split_whitespace().any(|tok| tok == "wallet-nav-actions-pill"))
                }) {
                    if let Some(pr) = node_rect(&session, pill_id) {
                        if pr.h >= 26.0 && br.h < pr.h - 8.0 && component_issues.len() < 20 {
                            component_issues.push(format!(
                                "squished .wallet-nav-chrome-btn ({:.1}x{:.1}) inside .wallet-nav-actions-pill ({:.1}x{:.1})",
                                br.w, br.h, pr.w, pr.h
                            ));
                        }
                    }
                }
            }
            let has_text = session.tree.nodes.iter().flatten().any(|n| {
                n.id != bid
                    && session.tree.ancestors(n.id).contains(&bid)
                    && !session.tree.ancestors(n.id).iter().any(|&aid| {
                        session.tree.get(aid).and_then(|a| a.tag()) == Some("svg")
                    })
                    && n.text().is_some_and(|t| !t.trim().is_empty())
            });
            let svgs: Vec<NodeId> = session.tree.nodes.iter().flatten().filter(|n| {
                n.tag() == Some("svg") && session.tree.ancestors(n.id).contains(&bid)
            }).map(|n| n.id).collect();
            if svgs.len() == 1 && !has_text {
                if let Some(sr) = node_rect(&session, svgs[0]) {
                    let dx = ((sr.x + sr.w / 2.0) - (br.x + br.w / 2.0)).abs();
                    let dy = ((sr.y + sr.h / 2.0) - (br.y + br.h / 2.0)).abs();
                    if (dx > 3.5 || dy > 3.5) && component_issues.len() < 20 {
                        component_issues.push(format!(
                            "icon off-center in .{} ({:.1}x{:.1}): svg delta dx={:.1} dy={:.1}",
                            cls, br.w, br.h, dx, dy
                        ));
                    }
                    if ((sr.w - sr.h).abs() > 1.5 || sr.w < 12.0 || sr.h < 12.0) && component_issues.len() < 20 {
                        component_issues.push(format!(
                            "squished svg in .{} ({:.1}x{:.1}): svg={:.1}x{:.1}",
                            cls, br.w, br.h, sr.w, sr.h
                        ));
                    }
                }
            }
        }
    }

    // (b) Dropdown bounds & placement
    for &did in &dropdown_ids {
        if let Some(dr) = node_rect(&session, did) {
            let id_name = session.tree.get(did).and_then(|n| n.attr("id")).unwrap_or("dropdown");
            if dr.x < -1.0 || dr.right() > width as f32 + 1.0 || dr.bottom() > height as f32 + 1.0 {
                component_issues.push(format!(
                    "#{id_name} ({:.1},{:.1},{:.1}x{:.1}) extends outside viewport {width}x{height}",
                    dr.x, dr.y, dr.w, dr.h
                ));
            }
            if dr.w < 120.0 || dr.h < 40.0 {
                component_issues.push(format!("#{id_name} collapsed ({:.1}x{:.1})", dr.w, dr.h));
            }
        }
    }

    // (c) Hero action buttons (Send / Swap / Receive) height & vertical alignment parity
    if let Some(wa) = find_visible_by_class(&session, "wallet-actions") {
        let btns: Vec<(NodeId, RectBox)> = session.tree.get(wa).map(|n| {
            n.children.iter().filter_map(|&cid| {
                let r = node_rect(&session, cid)?;
                (r.w > 10.0 && r.h > 10.0).then_some((cid, r))
            }).collect()
        }).unwrap_or_default();
        if btns.len() >= 2 {
            let h0 = btns[0].1.h;
            let y0 = btns[0].1.y;
            for &(bid, br) in &btns[1..] {
                if (br.h - h0).abs() > 2.0 || (br.y - y0).abs() > 2.0 {
                    component_issues.push(format!(
                        "wallet-actions button {} misaligned (y={:.1},h={:.1} vs first y={:.1},h={:.1})",
                        node_label(&session, bid), br.y, br.h, y0, h0
                    ));
                }
            }
        }
    }

    // (d) Titlebar vertical alignment (brand vs titlebar-end)
    if let Some(tb) = find_visible_by_class(&session, "titlebar") {
        if let Some(tbr) = node_rect(&session, tb) {
            if let Some(te) = find_visible_by_class(&session, "titlebar-end") {
                if let Some(ter) = node_rect(&session, te) {
                    if ter.right() > tbr.right() + 2.0 {
                        component_issues.push(format!("titlebar-end overflows titlebar ({:.1} > {:.1})", ter.right(), tbr.right()));
                    }
                }
            }
        }
    }

    // (e) Compact bottom nav tabs (<= 900px): all 6 tabs equal height & inside track
    if width <= handcash_app::shell::HANDCASH_COMPACT_BREAKPOINT_PX as u32 {
        if let Some(track) = find_visible_by_class(&session, "wallet-nav-bar-track") {
            if let Some(tr) = node_rect(&session, track) {
                let tabs: Vec<RectBox> = session.tree.get(track).map(|n| {
                    n.children.iter().filter_map(|&cid| {
                        let r = node_rect(&session, cid)?;
                        (r.w > 4.0 && r.h > 4.0).then_some(r)
                    }).collect()
                }).unwrap_or_default();
                if !tabs.is_empty() {
                    let min_w = tabs.iter().map(|r| r.w).fold(f32::INFINITY, f32::min);
                    let max_w = tabs.iter().map(|r| r.w).fold(0.0f32, f32::max);
                    if max_w - min_w > 6.0 {
                        component_issues.push(format!("compact bottom nav tab widths uneven: min={min_w:.1} max={max_w:.1}"));
                    }
                    if tr.bottom() > height as f32 + 1.0 {
                        component_issues.push(format!("compact bottom nav extends past viewport bottom ({:.1} > {height})", tr.bottom()));
                    }
                }
            }
        }
    }

    // (f) QR image checks on screens that render a QR code (receive)
    if spec.name.ends_with("receive") {
        let imgs: Vec<(NodeId, RectBox)> = session.tree.nodes.iter().flatten().filter_map(|n| {
            if n.tag() == Some("img") {
                let r = node_rect(&session, n.id)?;
                (r.w >= 48.0 && r.h >= 48.0).then_some((n.id, r))
            } else { None }
        }).collect();
        if imgs.is_empty() {
            component_issues.push(format!("{} missing visible QR <img> (>=48px)", spec.name));
        } else {
            for (img_id, ir) in imgs {
                if (ir.w - ir.h).abs() > 2.0 {
                    component_issues.push(format!("QR <img> non-square: {:.1}x{:.1}", ir.w, ir.h));
                }
                let qr_clipped_offscreen = ir.bottom() <= 0.0
                    || ir.y >= height as f32
                    || session.tree.ancestors(img_id).into_iter().any(|anc| {
                        let Some(an) = session.tree.get(anc) else { return false; };
                        if an.scroll.max_scroll_y() <= 0.5 {
                            return false;
                        }
                        node_rect(&session, anc).is_some_and(|ar| {
                            ir.bottom() <= ar.y + 1.0 || ir.y >= ar.bottom() - 1.0
                        })
                    });
                if !qr_clipped_offscreen {
                    if !painted_images.iter().any(|(nid, _, _)| *nid == img_id) {
                        component_issues.push("QR <img> not in painted_images".into());
                    }
                    if let Some(luma) = frame_mean_luma_in_rect(&frame, ir) {
                        if luma < 70.0 {
                            component_issues.push(format!("QR <img> rendered too dark (mean luma {luma:.1} < 70)"));
                        }
                    }
                }
            }
        }
    }
    // (f2) Sign-in / migration panel check on screens/auth-signin
    if spec.name.ends_with("auth-signin") {
        let has_panel = session.tree.nodes.iter().flatten().any(|n| {
            n.attr("data-aeon-scope") == Some("device-signin")
                && node_rect(&session, n.id).is_some_and(|r| r.w > 120.0 && r.h > 80.0)
        });
        if !has_panel {
            component_issues.push("screens/auth-signin missing visible [data-aeon-scope='device-signin'] panel".into());
        }
    }

    // (g) Friends cards/rows check on screens/friends
    if spec.name.ends_with("friends") {
        let friend_cards = find_all_class(&session, "friend-grid-card");
        let collection_cards = find_all_class(&session, "collection-card");
        let friend_rows = find_all_class(&session, "friend-row");
        if friend_cards.is_empty() && collection_cards.is_empty() && friend_rows.is_empty() {
            component_issues.push("friends screen rendered 0 friend cards/rows despite 2 seeded friends".into());
        }
    }

    // (h) Check button text nodes for tight/clipped fit inside buttons
    for node in session.tree.nodes.iter().flatten() {
        if node.tag() != Some("button") || is_ignorable_node(&session, node.id) { continue; }
        let Some(br) = node_rect(&session, node.id) else { continue; };
        if br.w < 20.0 || br.h < 16.0 { continue; }
        let clip = clip_rect_for(&session, node.id);
        if br.bottom() < clip.y || br.y > clip.bottom() { continue; }
        for child in session.tree.nodes.iter().flatten() {
            if child.text().map(str::trim).is_none_or(|t| t.is_empty()) { continue; }
            if !session.tree.ancestors(child.id).contains(&node.id) { continue; }
            if is_ignorable_node(&session, child.id) { continue; }
            // Intentional horizontal marquee labels inside overflow-clipped buttons (e.g. status pill).
            let in_marquee_clip = session.tree.ancestors(child.id).into_iter().any(|anc| {
                session.tree.get(anc).is_some_and(|n| {
                    n.attr("data-aeon-scope") == Some("text-overflow")
                        && n.attr("data-aeon-mode") == Some("carousel")
                })
            });
            if in_marquee_clip { continue; }
            let Some(tr) = node_rect(&session, child.id) else { continue; };
            if tr.w <= 1.0 || tr.h <= 1.0 { continue; }
            if (tr.right() > br.right() + 2.0 || tr.x < br.x - 2.0 || tr.bottom() > br.bottom() + 2.0 || tr.y < br.y - 2.0) && component_issues.len() < 20 {
                component_issues.push(format!(
                    "text {} ({:.1}x{:.1}) overflows button {} ({:.1}x{:.1})",
                    node_label(&session, child.id), tr.w, tr.h,
                    node_label(&session, node.id), br.w, br.h
                ));
            }
        }
    }

    // (i) Vertical scrollability: any overflowing content inside .wallet-nav-stage or .auth-shell must be reachable via an ancestor scroller
    {
        let stage_id = find_visible_by_class(&session, "wallet-nav-stage");
        let auth_id = find_visible_by_class(&session, "auth-shell");
        let stage_bottom = stage_id.and_then(|id| node_rect(&session, id)).map(|r| r.bottom());
        let auth_bottom = auth_id.and_then(|id| node_rect(&session, id)).map(|r| r.bottom());
        let mut unscrollable_count = 0usize;
        for node in session.tree.nodes.iter().flatten() {
            if is_ignorable_node(&session, node.id) { continue; }
            let is_content = matches!(node.tag(), Some("button" | "input" | "textarea"))
                || node.text().map(str::trim).is_some_and(|t| !t.is_empty());
            if !is_content { continue; }
            if dropdown_ids.iter().any(|&did| node.id == did || session.tree.ancestors(node.id).contains(&did)) {
                continue;
            }
            let Some(r) = node_rect(&session, node.id) else { continue; };
            if r.w < 2.0 || r.h < 2.0 { continue; }
            let ancs = session.tree.ancestors(node.id);
            let container_bottom = if let (Some(sid), Some(sb)) = (stage_id, stage_bottom) {
                if ancs.contains(&sid) { Some(sb.min(height as f32)) } else { None }
            } else {
                None
            }.or_else(|| {
                if let (Some(aid), Some(ab)) = (auth_id, auth_bottom) {
                    if ancs.contains(&aid) { Some(ab.min(height as f32)) } else { None }
                } else {
                    None
                }
            });
            let Some(cbot) = container_bottom else { continue; };
            if r.bottom() <= cbot + 6.0 { continue; }
            let max_reachable = ancs.iter().filter_map(|&anc| {
                let an = session.tree.get(anc)?;
                let ms = an.scroll.max_scroll_y();
                if ms <= 0.5 { return None; }
                let ar = node_rect(&session, anc)?;
                Some(ar.bottom().min(cbot) + ms)
            }).fold(0.0f32, f32::max);
            if max_reachable + 6.0 < r.bottom() && unscrollable_count < 6 && component_issues.len() < 20 {
                unscrollable_count += 1;
                component_issues.push(format!(
                    "unscrollable overflow: {} bottom={:.1} > container_bottom={:.1} (max_reachable={:.1})",
                    node_label(&session, node.id), r.bottom(), cbot, max_reachable
                ));
            }
        }
    }

    // 4. Visual & contrast checks
    if !frame_has_variance(&frame) {
        visual_issues.push("rendered PNG appears blank or single-color".into());
    }
    let border_luma = frame_border_luma(&frame);
    if dark && border_luma > 60.0 {
        visual_issues.push(format!("dark theme background too bright (luma={border_luma:.1} > 60)"));
    }
    if !dark && border_luma < 180.0 {
        visual_issues.push(format!("light theme background too dark (luma={border_luma:.1} < 180)"));
    }
    for node in session.tree.nodes.iter().flatten() {
        if is_ignorable_node(&session, node.id) { continue; }
        let is_primary_btn = has_class(&session, node.id, "btn-primary");
        let is_heading = matches!(node.tag(), Some("h1" | "h2"));
        if !is_primary_btn && !is_heading { continue; }
        let Some(r) = node_rect(&session, node.id) else { continue; };
        if r.w < 20.0 || r.h < 14.0 || r.y < 0.0 || r.bottom() > height as f32 { continue; }
        if let Some((min_l, max_l)) = frame_luma_spread_in_rect(&frame, r) {
            if max_l - min_l < 14.0 {
                let txt: String = node.children.iter().filter_map(|&c| session.tree.get(c).and_then(|cn| cn.text())).collect::<Vec<_>>().join(" ");
                let parent_lbl = node.parent.map(|p| node_label(&session, p)).unwrap_or_default();
                visual_issues.push(format!(
                    "low contrast / invisible text in {} [parent={}, text='{}', rect=({:.0},{:.0} {:.0}x{:.0})] (luma spread {:.1}..{:.1})",
                    node_label(&session, node.id), parent_lbl, txt.trim(), r.x, r.y, r.w, r.h, min_l, max_l
                ));
            }
        }
    }

    let receive_qr_rect = find_visible_by_class(&session, "receive-qr-frame").and_then(|id| node_rect(&session, id));
    let receive_qr_spread = receive_qr_rect.and_then(|r| frame_luma_spread_in_rect(&frame, r));
    let receive_qr_luma = receive_qr_rect.and_then(|r| frame_mean_luma_in_rect(&frame, r));
    if let Some((min_l, max_l)) = receive_qr_spread {
        if max_l - min_l < 30.0 {
            component_issues.push(format!(
                "receive-qr-frame ({:.1}x{:.1}) appears blank/unrendered (luma {:.1}, spread {:.1}..{:.1}) — uses dangerous_inner_html instead of <img> data URI",
                receive_qr_rect.unwrap().w, receive_qr_rect.unwrap().h, receive_qr_luma.unwrap_or(0.0), min_l, max_l
            ));
        }
    }

    let state_json = json!({
        "declared": { "about": spec.about, "fixture": spec.name, "theme": theme, "width": width, "height": height },
        "layout": {
            "total_nodes": total_nodes,
            "mount_ms": (mount_ms * 100.0).round() / 100.0,
            "paint_ms": (paint_ms * 100.0).round() / 100.0,
            "border_luma": (border_luma * 10.0).round() / 10.0,
            "nav_errors": nav_errors,
            "overflows": overflows,
            "clipping": clipping,
            "overlaps": overlaps,
            "collapsed": collapsed,
            "occlusions": occlusions,
            "misalignments": misalignments,
            "visual_issues": visual_issues,
            "component_issues": component_issues,
            "rects": {
                "receive_qr_frame": receive_qr_rect.map(|r| r.to_json()),
                "receive_qr_luma": receive_qr_luma,
                "receive_qr_spread": receive_qr_spread,
                "status_pill": find_visible_by_class(&session, "status-pill").and_then(|id| node_rect(&session, id)).map(|r| r.to_json()),
                "status_pill_label": find_visible_by_class(&session, "status-pill-label").and_then(|id| node_rect(&session, id)).map(|r| r.to_json()),
                "wallet_balance": find_visible_by_class(&session, "wallet-balance").and_then(|id| node_rect(&session, id)).map(|r| r.to_json()),
                "fiat_dropdown": session.tree.nodes.iter().flatten().find(|n| n.attr("id") == Some("fiat-currency-dropdown")).and_then(|n| node_rect(&session, n.id)).map(|r| r.to_json()),
                "account_dropdown": session.tree.nodes.iter().flatten().find(|n| n.attr("id") == Some("wallet-account-dropdown")).and_then(|n| node_rect(&session, n.id)).map(|r| r.to_json()),
                "bsv_carousel": find_visible_by_class(&session, "bsv-carousel").and_then(|id| node_rect(&session, id)).map(|r| r.to_json()),
                "bsv_carousel_dots": find_visible_by_class(&session, "bsv-carousel-dots").and_then(|id| node_rect(&session, id)).map(|r| r.to_json()),
                "wallet_nav_stage": find_visible_by_class(&session, "wallet-nav-stage").and_then(|id| node_rect(&session, id)).map(|r| r.to_json()),
                "wallet_nav_bar": find_visible_by_class(&session, "wallet-nav-bar").and_then(|id| node_rect(&session, id)).map(|r| r.to_json()),
            }
        }
    });
    let state_path = out_dir.join(format!("{base_name}.state.json"));
    std::fs::write(&state_path, serde_json::to_string_pretty(&state_json).unwrap())
        .map_err(|e| format!("write state.json failed: {e}"))?;
    let _ = std::fs::remove_dir_all(&temp_dir);

    Ok(ScreenShotEval {
        fixture: spec.name.clone(),
        theme: theme.to_string(),
        width,
        mount_ms,
        paint_ms,
        total_nodes,
        nav_errors,
        overflows,
        clipping,
        overlaps,
        collapsed,
        occlusions,
        misalignments,
        visual_issues,
        component_issues,
        frame,
    })
}

// ─────────────────────────────────────────────────────────────────────────────
// Permission gating RSI visual, layout, focus & interaction audit (`--group permissions`)
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
struct PermissionsFixtureFile {
    group: String,
    themes: Vec<String>,
    widths: Vec<u32>,
    #[serde(default = "default_height")]
    height: u32,
    fixtures: Vec<PermissionFixtureSpec>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PermissionFixtureSpec {
    name: String,
    about: String,
    vault: String,
    prompt: String,
    #[serde(default)]
    steps: Vec<NavStepSpec>,
    #[serde(default)]
    expect_toast: Option<String>,
    #[serde(default)]
    expect_idle: bool,
}

fn build_demo_permission(kind: &str) -> Option<handcash_app::brc100_native::PendingPermissionModal> {
    use handcash_app::brc100_native::PendingPermissionModal;
    use handcash_app::ui::permissions::{PendingPromptView, SpendingAuthorizationDeclaration};
    match kind {
        "connect" => Some(PendingPermissionModal::Connect(PendingPromptView {
            id: 101,
            kind: "connect".into(),
            origin: "https://market.handcash.io".into(),
            app_name: "HandCash Market".into(),
            method: "waitForAuthentication".into(),
            title: "Connect to HandCash Market".into(),
            summary: "HandCash Market wants to connect to this wallet.".into(),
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
        })),
        "connect-monthly-cap" => Some(PendingPermissionModal::Connect(PendingPromptView {
            id: 102,
            kind: "connect".into(),
            origin: "https://play.handcash.io".into(),
            app_name: "HandCash Arcade".into(),
            method: "waitForAuthentication".into(),
            title: "Connect to HandCash Arcade".into(),
            summary: "HandCash Arcade wants to connect to this wallet.".into(),
            details: vec![],
            grant_duration: "week".into(),
            amount_primary: None,
            amount_secondary: None,
            amount_label: None,
            amount_note: None,
            item_outpoint: None,
            token_id: None,
            item_name: None,
            item_image_url: None,
            preview_kind: None,
            monthly_cap: Some(SpendingAuthorizationDeclaration {
                amount_sats: 100_000,
                label: "Up to $5/month".into(),
            }),
            signing_required: false,
        })),
        "action-payment" => Some(PendingPermissionModal::Action(PendingPromptView {
            id: 103,
            kind: "action".into(),
            origin: "https://market.handcash.io".into(),
            app_name: "HandCash Market".into(),
            method: "createAction".into(),
            title: "Pay app".into(),
            summary: "Buy digital pack from HandCash Market".into(),
            details: vec![
                "Recipient: market.handcash.io".into(),
                "Network fee: ~12 sats".into(),
            ],
            grant_duration: "session".into(),
            amount_primary: Some("$2.50".into()),
            amount_secondary: Some("0.0518 BSV".into()),
            amount_label: None,
            amount_note: None,
            item_outpoint: None,
            token_id: None,
            item_name: None,
            item_image_url: None,
            preview_kind: None,
            monthly_cap: None,
            signing_required: false,
        })),
        "mint-token-gated" => Some(PendingPermissionModal::Action(PendingPromptView {
            id: 104,
            kind: "action".into(),
            origin: "https://studio.handcash.io".into(),
            app_name: "HandCash Studio".into(),
            method: "createAction".into(),
            title: "Mint token".into(),
            summary: "Mint 1,000 FOUNDER tokens backed by your identity".into(),
            details: vec![
                "Symbol: FOUNDER".into(),
                "Supply: 1,000".into(),
                "Protocol: BNT / Sigma".into(),
                "Network: mainnet".into(),
            ],
            grant_duration: "session".into(),
            amount_primary: None,
            amount_secondary: None,
            amount_label: Some("100 sats".into()),
            amount_note: Some("plus network fee".into()),
            item_outpoint: None,
            token_id: Some("a1b2c3d4e5f60718293a4b5c6d7e8f90_0".into()),
            item_name: Some("Founder Token".into()),
            item_image_url: None,
            preview_kind: Some("token".into()),
            monthly_cap: None,
            signing_required: true,
        })),
        "item-transfer" => Some(PendingPermissionModal::Action(PendingPromptView {
            id: 105,
            kind: "action".into(),
            origin: "https://market.handcash.io".into(),
            app_name: "HandCash Market".into(),
            method: "createAction".into(),
            title: "Send item".into(),
            summary: "Transfer Emerald Crystal #42 to marketplace escrow".into(),
            details: vec![
                "Collection: Crystals".into(),
                "Origin verified".into(),
            ],
            grant_duration: "session".into(),
            amount_primary: None,
            amount_secondary: None,
            amount_label: Some("1 sat".into()),
            amount_note: Some("collectable output".into()),
            item_outpoint: Some("deadbeef00112233445566778899aabbccddeeff_0".into()),
            token_id: None,
            item_name: Some("Emerald Crystal #42".into()),
            item_image_url: None,
            preview_kind: Some("collectable".into()),
            monthly_cap: None,
            signing_required: false,
        })),
        "accept-incoming" => Some(PendingPermissionModal::Action(PendingPromptView {
            id: 106,
            kind: "action".into(),
            origin: "https://rewards.handcash.io".into(),
            app_name: "HandCash Rewards".into(),
            method: "internalizeAction".into(),
            title: "Accept incoming funds".into(),
            summary: "Deposit 5,000 sats daily reward into your wallet".into(),
            details: vec!["Incoming plain BSV payment".into()],
            grant_duration: "session".into(),
            amount_primary: Some("$0.24".into()),
            amount_secondary: Some("0.00005 BSV".into()),
            amount_label: None,
            amount_note: None,
            item_outpoint: None,
            token_id: None,
            item_name: None,
            item_image_url: None,
            preview_kind: None,
            monthly_cap: None,
            signing_required: false,
        })),
        "signature-long-host" => Some(PendingPermissionModal::Action(PendingPromptView {
            id: 107,
            kind: "action".into(),
            origin: "https://brc-cloud.bcryderman.workers.dev".into(),
            app_name: "brc-cloud.bcryderman.workers.dev".into(),
            method: "createSignature".into(),
            title: "Sign data".into(),
            summary: "brc-cloud.bcryderman.workers.dev requests createSignature. Approve only if you initiated this request.".into(),
            details: vec!["protocol: wallet identity proof".into()],
            grant_duration: "session".into(),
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
        })),
        _ => None,
    }
}

fn run_permissions_audit(
    fixture_dir: &Path,
    out_dir: &Path,
    fixture_filter: Option<&str>,
) -> Result<(), String> {
    let path = fixture_dir.join("permissions.json");
    let raw = std::fs::read_to_string(&path)
        .map_err(|e| format!("read {} failed: {e}", path.display()))?;
    let file: PermissionsFixtureFile =
        serde_json::from_str(&raw).map_err(|e| format!("parse permissions.json failed: {e}"))?;

    let mut renderer =
        HeadlessRenderer::new().map_err(|e| format!("HeadlessRenderer::new failed: {e}"))?;

    let mut evals: Vec<ScreenShotEval> = Vec::new();
    for spec in &file.fixtures {
        if let Some(f) = fixture_filter {
            if !spec.name.starts_with(f) && f != file.group {
                continue;
            }
        }
        for theme in &file.themes {
            for &width in &file.widths {
                let ev = eval_permission_shot(&mut renderer, spec, theme, width, file.height, out_dir)?;
                eprintln!(
                    "[rsi-permissions] {} --{}--{}  nodes={} nav={} ovf={} clip={} ovlp={} coll={} occl={} align={} vis={} comp={}",
                    ev.fixture,
                    ev.theme,
                    ev.width,
                    ev.total_nodes,
                    ev.nav_errors.len(),
                    ev.overflows.len(),
                    ev.clipping.len(),
                    ev.overlaps.len(),
                    ev.collapsed.len(),
                    ev.occlusions.len(),
                    ev.misalignments.len(),
                    ev.visual_issues.len(),
                    ev.component_issues.len(),
                );
                evals.push(ev);
            }
        }
    }

    if evals.is_empty() {
        return Err("no permission fixtures matched".into());
    }

    let mut theme_diff_issues: Vec<String> = Vec::new();
    for a in &evals {
        if a.theme != "dark" { continue; }
        if let Some(b) = evals.iter().find(|x| x.fixture == a.fixture && x.width == a.width && x.theme == "light") {
            let ratio = a.frame.diff_ratio(&b.frame, 12).unwrap_or(0.0);
            if ratio < 0.08 {
                theme_diff_issues.push(format!("{}@{}px dark vs light diff_ratio={:.3} < 0.08", a.fixture, a.width, ratio));
            }
        }
    }

    let mut fixtures_map = Map::new();
    let mut by_fixture: BTreeMap<String, Vec<&ScreenShotEval>> = BTreeMap::new();
    for ev in &evals {
        by_fixture.entry(ev.fixture.clone()).or_default().push(ev);
    }
    let mut total_all_issues = theme_diff_issues.len();
    for (fname, shots) in by_fixture {
        let total_issues: usize = shots.iter().map(|s| s.total_issues()).sum();
        total_all_issues += total_issues;
        let details: Vec<Value> = shots.iter().map(|s| json!({
            "theme": s.theme,
            "width": s.width,
            "nav_errors": s.nav_errors,
            "overflows": s.overflows,
            "clipping": s.clipping,
            "overlaps": s.overlaps,
            "collapsed": s.collapsed,
            "occlusions": s.occlusions,
            "misalignments": s.misalignments,
            "visual_issues": s.visual_issues,
            "component_issues": s.component_issues,
        })).collect();
        fixtures_map.insert(fname, json!({
            "status": if total_issues == 0 { "pass" } else { "fail" },
            "total_issues": total_issues,
            "shots": details,
        }));
    }

    let scorecard = json!({
        "group": "permissions",
        "status": if total_all_issues == 0 { "pass" } else { "fail" },
        "total_issues": total_all_issues,
        "shots_rendered": evals.len(),
        "theme_diff_issues": theme_diff_issues,
        "fixtures": fixtures_map,
    });
    let scorecard_path = out_dir.join("scorecard.json");
    std::fs::write(&scorecard_path, serde_json::to_string_pretty(&scorecard).unwrap())
        .map_err(|e| format!("write scorecard.json failed: {e}"))?;
    eprintln!("[rsi-permissions] wrote {} ({} shots, total_issues={total_all_issues})", scorecard_path.display(), evals.len());
    Ok(())
}

fn eval_permission_shot(
    renderer: &mut HeadlessRenderer,
    spec: &PermissionFixtureSpec,
    theme: &str,
    width: u32,
    height: u32,
    out_dir: &Path,
) -> Result<ScreenShotEval, String> {
    handcash_app::brc100_native::cancel_all_pending_permissions();

    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let safe_name = spec.name.replace('/', "--");
    let temp_dir = std::env::temp_dir().join(format!("hc-rsi-perm-{safe_name}-{theme}-{width}-{}-{nanos}", std::process::id()));
    let svc = AppServices::open_in(temp_dir.clone(), false)?;

    match spec.vault.as_str() {
        "unlocked" => {
            let (summary, _phrase) = svc.create_vault("alice", "rsi-fixture-pass", "main")?;
            let key = format!(
                "handcash.brc100.claimedHandle:wallet:{}:{}:{}",
                summary.chain,
                summary.account_index,
                summary.identity_key.to_ascii_lowercase()
            );
            let payload = json!({
                "handle": "alice",
                "display": "$alice",
                "identityKey": summary.identity_key,
            });
            svc.durable.set(&key, &payload.to_string(), false);
        }
        "locked" => {
            let (_summary, _phrase) = svc.create_vault("alice", "rsi-fixture-pass", "main")?;
            svc.lock();
        }
        _ => {}
    }

    if let Some(modal) = build_demo_permission(&spec.prompt) {
        handcash_app::brc100_native::enqueue_demo_permission(modal);
    }

    let dark = theme == "dark";
    svc.save_appearance(if dark { AppearancePreference::Dark } else { AppearancePreference::Light });
    let t_mount = Instant::now();
    let dom = VirtualDom::new(HandCashApp);
    dom.provide_root_context(Arc::clone(&svc));
    let mut session = AeonNativeSession::from_virtual_dom(dom, width as f32, height as f32);
    let mount_ms = t_mount.elapsed().as_secs_f64() * 1000.0;

    let mut nav_errors: Vec<String> = Vec::new();
    for step in &spec.steps {
        let target = if let Some(ref tab) = step.click_tab {
            find_visible_tab(&session, tab).ok_or_else(|| format!("missing visible tab '{tab}'"))
        } else if let Some(ref txt) = step.click_text {
            find_visible_button_by_text(&session, txt).ok_or_else(|| format!("missing visible button text '{txt}'"))
        } else if let Some(ref cls) = step.click_class {
            find_visible_by_class(&session, cls).ok_or_else(|| format!("missing visible class '.{cls}'"))
        } else if let Some(ref title) = step.click_title {
            find_visible_by_title(&session, title).ok_or_else(|| format!("missing visible title '{title}'"))
        } else {
            Err("empty step".into())
        };
        match target {
            Ok(id) => {
                if let Err(e) = click_node(&mut session, id, height as f32) {
                    nav_errors.push(e);
                }
                session.sync();
            }
            Err(e) => nav_errors.push(e),
        }
    }

    let t_paint = Instant::now();
    let _ = session.paint_scene();
    let paint_ms = t_paint.elapsed().as_secs_f64() * 1000.0;
    let painted_images = session.painted_images().to_vec();

    let frame = renderer
        .render_session(&mut session, HeadlessRenderOptions::default())
        .map_err(|e| format!("headless render failed: {e}"))?;

    let base_name = format!("{safe_name}--{theme}--{width}");
    let png_path = out_dir.join(format!("{base_name}.png"));
    frame.save_png(&png_path).map_err(|e| format!("save_png failed: {e}"))?;

    let total_nodes = session.tree.nodes.iter().flatten().count();
    let mut overflows: Vec<String> = Vec::new();
    let mut clipping: Vec<String> = Vec::new();
    let mut overlaps: Vec<String> = Vec::new();
    let mut collapsed: Vec<String> = Vec::new();
    let mut occlusions: Vec<String> = Vec::new();
    let mut misalignments: Vec<String> = Vec::new();
    let mut visual_issues: Vec<String> = Vec::new();
    let mut component_issues: Vec<String> = Vec::new();

    // Generic viewport overflow & collapsed control checks
    for node in session.tree.nodes.iter().flatten() {
        if is_ignorable_node(&session, node.id) { continue; }
        let Some(rect) = node_rect(&session, node.id) else { continue; };
        if !rect.is_valid() || rect.w <= 0.0 || rect.h <= 0.0 { continue; }
        let in_h_scroller = session.tree.ancestors(node.id).into_iter().any(|anc| {
            session.tree.get(anc).is_some_and(|n| {
                n.scroll.max_scroll_x() > 0.0
                    || n.attr("data-aeon-scope") == Some("text-overflow")
                    || n.attr("data-aeon-part") == Some("viewport")
                    || n.attr("class").is_some_and(|c| {
                        c.split_whitespace().any(|tok| matches!(tok, "ticker-track" | "ticker-marquee" | "ticker-viewport" | "id-deck" | "wallet-ticker-strip" | "text-overflow-carousel"))
                    })
            })
        });
        if !in_h_scroller && (rect.right() > width as f32 + 2.0 || rect.x < -2.0) {
            if overflows.len() < 20 {
                overflows.push(format!(
                    "{} rect=({:.1},{:.1},{:.1}x{:.1}) outside 0..{width}",
                    node_label(&session, node.id), rect.x, rect.y, rect.w, rect.h
                ));
            }
        }
        let in_dots = session.tree.ancestors(node.id).into_iter().any(|anc| {
            session.tree.get(anc).and_then(|n| n.attr("class")).is_some_and(|c| c.contains("bsv-carousel-dots"))
        });
        if matches!(node.tag(), Some("button" | "input" | "textarea")) && !in_dots {
            if rect.w < 12.0 || rect.h < 12.0 {
                if collapsed.len() < 15 {
                    collapsed.push(format!("{} tiny {:.1}x{:.1}", node_label(&session, node.id), rect.w, rect.h));
                }
            }
        }
        if node.tag() == Some("img") && !has_class(&session, node.id, "app-avatar-img") && !has_class(&session, node.id, "bsv-logo") && !painted_images.iter().any(|(nid, _, _)| *nid == node.id) {
            collapsed.push(format!("{} unpainted img ({:.1}x{:.1})", node_label(&session, node.id), rect.w, rect.h));
        }
    }

    // Permission-specific sibling overlap checks
    for parent in session.tree.nodes.iter().flatten() {
        if is_ignorable_node(&session, parent.id) { continue; }
        let pcls = parent.attr("class").unwrap_or("");
        let in_perm = pcls.split_whitespace().any(|t| matches!(
            t,
            "permission-modal" | "permission-side-panel" | "permission-request-panel" | "permission-request-scroll" | "permission-request-actions" | "wallet-action-bar" | "connect-app-hero" | "scope-list" | "scope-row" | "grant-duration" | "auto-pay" | "auto-pay-params" | "permission-meta" | "permission-item-preview" | "action-amount" | "compact-only-permission"
        ));
        if !in_perm { continue; }
        let children: Vec<(NodeId, RectBox)> = parent.children.iter().filter_map(|&cid| {
            if is_ignorable_node(&session, cid) { return None; }
            let cr = node_rect(&session, cid)?;
            if cr.w > 1.5 && cr.h > 1.5 { Some((cid, cr)) } else { None }
        }).collect();
        if children.len() >= 2 && children.len() <= 24 {
            for i in 0..children.len() {
                for j in (i + 1)..children.len() {
                    let (a_id, a) = children[i];
                    let (b_id, b) = children[j];
                    let ox = a.right().min(b.right()) - a.x.max(b.x);
                    let oy = a.bottom().min(b.bottom()) - a.y.max(b.y);
                    if ox > 3.0 && oy > 3.0 && overlaps.len() < 20 {
                        overlaps.push(format!(
                            "in {}: {} overlaps {} by {:.1}x{:.1}px",
                            node_label(&session, parent.id),
                            node_label(&session, a_id),
                            node_label(&session, b_id),
                            ox, oy
                        ));
                    }
                }
            }
        }
    }

    // Focus safety check: approval UI must never set autofocus on any button
    for node in session.tree.nodes.iter().flatten() {
        if node.tag() == Some("button") && node.attr("autofocus").is_some() {
            component_issues.push(format!("focus safety violation: autofocus on {}", node_label(&session, node.id)));
        }
    }

    // Button text fit inside permission buttons & hit-test occlusion
    let active_perm_active = spec.expect_toast.is_none() && !spec.expect_idle;
    for node in session.tree.nodes.iter().flatten() {
        if node.tag() != Some("button") || is_ignorable_node(&session, node.id) { continue; }
        let Some(br) = node_rect(&session, node.id) else { continue; };
        if br.w < 20.0 || br.h < 16.0 || br.bottom() < 0.0 || br.y > height as f32 { continue; }
        let in_perm_tree = session.tree.ancestors(node.id).into_iter().any(|a| {
            session.tree.get(a).and_then(|n| n.attr("class")).is_some_and(|c| {
                c.contains("permission-") || c.contains("wallet-action-bar")
            })
        });
        if in_perm_tree {
            for child in session.tree.nodes.iter().flatten() {
                if child.text().map(str::trim).is_none_or(|t| t.is_empty()) { continue; }
                if !session.tree.ancestors(child.id).contains(&node.id) { continue; }
                if is_ignorable_node(&session, child.id) { continue; }
                let Some(tr) = node_rect(&session, child.id) else { continue; };
                if tr.w <= 1.0 || tr.h <= 1.0 { continue; }
                if (tr.right() > br.right() + 2.0 || tr.x < br.x - 2.0 || tr.bottom() > br.bottom() + 2.0 || tr.y < br.y - 2.0) && clipping.len() < 20 {
                    clipping.push(format!(
                        "text {} ({:.1}x{:.1}) overflows button {} ({:.1}x{:.1})",
                        node_label(&session, child.id), tr.w, tr.h,
                        node_label(&session, node.id), br.w, br.h
                    ));
                }
            }
            if node.attr("disabled").is_none() {
                let (cx, cy) = (br.x + br.w / 2.0, br.y + br.h / 2.0);
                if cx > 2.0 && cx < width as f32 - 2.0 && cy > 2.0 && cy < height as f32 - 2.0 {
                    if let Some(hit) = session.hit_test(cx, cy) {
                        if hit != node.id && !session.tree.ancestors(hit).contains(&node.id) && occlusions.len() < 15 {
                            occlusions.push(format!(
                                "{} at ({:.0},{:.0}) covered by {}",
                                node_label(&session, node.id), cx, cy, node_label(&session, hit)
                            ));
                        }
                    }
                }
            }
        }
    }

    // Mode-specific permission oracle checks
    let is_connect = spec.prompt.starts_with("connect");
    let is_mint = spec.prompt == "mint-token-gated";
    let is_compact = width <= handcash_app::shell::HANDCASH_COMPACT_BREAKPOINT_PX as u32;
    if active_perm_active {
        if spec.vault == "locked" {
            let scope_name = if is_connect { "connect-permission" } else { "action-permission" };
            let expected_state = "pending";
            match find_by_scope(&session, scope_name) {
                Some(sid) => {
                    let st = session.tree.get(sid).and_then(|n| n.attr("data-aeon-state"));
                    if st != Some(expected_state) {
                        component_issues.push(format!("{scope_name} state={st:?}, expected {expected_state}"));
                    }
                }
                None => component_issues.push(format!("missing locked modal scope {scope_name}")),
            }
            match find_visible_by_class(&session, "permission-backdrop").and_then(|id| node_rect(&session, id)) {
                Some(br) => {
                    if br.w < width as f32 - 4.0 || br.h < height as f32 - 4.0 {
                        component_issues.push(format!(".permission-backdrop ({:.1}x{:.1}) does not cover viewport {width}x{height}", br.w, br.h));
                    }
                }
                None => component_issues.push("missing visible .permission-backdrop".into()),
            }
            match find_visible_by_class(&session, "permission-modal").and_then(|id| node_rect(&session, id)) {
                Some(mr) => {
                    if mr.w < 260.0 || mr.h < 180.0 {
                        component_issues.push(format!(".permission-modal collapsed ({:.1}x{:.1})", mr.w, mr.h));
                    }
                    if mr.x < -1.0 || mr.right() > width as f32 + 1.0 || mr.y < -1.0 || mr.bottom() > height as f32 + 1.0 {
                        component_issues.push(format!(".permission-modal ({:.1},{:.1},{:.1}x{:.1}) outside viewport {width}x{height}", mr.x, mr.y, mr.w, mr.h));
                    }
                }
                None => component_issues.push("missing visible .permission-modal".into()),
            }
        } else if !is_compact {
            match find_by_scope(&session, "dashboard-side") {
                Some(sid) => {
                    let st = session.tree.get(sid).and_then(|n| n.attr("data-aeon-state"));
                    if st != Some("permission") {
                        component_issues.push(format!("dashboard-side state={st:?}, expected permission"));
                    }
                }
                None => component_issues.push("missing dashboard-side".into()),
            }
            if find_visible_by_class(&session, "permission-side-panel").and_then(|id| node_rect(&session, id)).is_none_or(|r| r.w < 220.0 || r.h < 250.0) {
                component_issues.push("missing or collapsed .permission-side-panel in desktop unlocked mode".into());
            }
            if find_visible_by_class(&session, "permission-request-actions").and_then(|id| node_rect(&session, id)).is_none_or(|r| r.h < 36.0 || r.bottom() > height as f32 + 1.0) {
                component_issues.push("missing or clipped .permission-request-actions footer in desktop side panel".into());
            }
            if find_visible_by_class(&session, "compact-only-permission").is_some() {
                component_issues.push(".compact-only-permission should be hidden at desktop width".into());
            }
        } else {
            if find_visible_by_class(&session, "compact-only-permission").and_then(|id| node_rect(&session, id)).is_none_or(|r| r.w < 240.0 || r.h < 180.0) {
                component_issues.push("missing or collapsed .compact-only-permission at compact width".into());
            }
            match find_visible_by_class(&session, "wallet-nav-bar") {
                Some(bar_id) => {
                    let has_perm = session.tree.get(bar_id).and_then(|n| n.attr("data-permission")).is_some();
                    let bar_cta = session.tree.get(bar_id).and_then(|n| n.attr("data-cta"));
                    if !has_perm {
                        component_issues.push(".wallet-nav-bar missing data-permission attribute".into());
                    }
                    if bar_cta != Some("primary") {
                        component_issues.push(format!(".wallet-nav-bar missing data-cta='primary' (got {bar_cta:?}) — compact CTA pill styling won't match"));
                    }
                }
                None => component_issues.push("missing visible .wallet-nav-bar at compact width".into()),
            }
            if find_visible_by_class(&session, "wallet-action-bar--nav").is_none() {
                component_issues.push("missing visible .wallet-action-bar--nav footer at compact width".into());
            }
        }

        // Prompt-specific content checks
        // Structural alignment checks: .permission-meta dt/dd must stack vertically and left-align
        for meta_id in find_all_class(&session, "permission-meta") {
            if is_ignorable_node(&session, meta_id) { continue; }
            let Some(meta_node) = session.tree.get(meta_id) else { continue; };
            for &row_id in &meta_node.children {
                let Some(row_node) = session.tree.get(row_id) else { continue; };
                let mut dt_rect = None;
                let mut dd_rect = None;
                for &cid in &row_node.children {
                    if let Some(cn) = session.tree.get(cid) {
                        if cn.tag() == Some("dt") { dt_rect = node_rect(&session, cid); }
                        if cn.tag() == Some("dd") { dd_rect = node_rect(&session, cid); }
                    }
                }
                if let (Some(dt), Some(dd)) = (dt_rect, dd_rect) {
                    if dd.y < dt.bottom() - 1.5 {
                        misalignments.push(format!(".permission-meta dt ({:.1}..{:.1}) and dd (y={:.1}) not vertically stacked", dt.y, dt.bottom(), dd.y));
                    }
                    if (dt.x - dd.x).abs() > 2.5 {
                        misalignments.push(format!(".permission-meta dt.x={:.1} != dd.x={:.1}", dt.x, dd.x));
                    }
                }
            }
        }
        // Modal action bar must be horizontally centered inside .permission-modal
        if let (Some(mr), Some(ar)) = (
            find_visible_by_class(&session, "permission-modal").and_then(|id| node_rect(&session, id)),
            find_visible_by_class(&session, "permission-request-actions").and_then(|id| node_rect(&session, id)),
        ) {
            let left_inset = ar.x - mr.x;
            let right_inset = mr.right() - ar.right();
            if (left_inset - right_inset).abs() > 6.0 {
                misalignments.push(format!(".permission-request-actions asymmetric inside .permission-modal: left={left_inset:.1}px right={right_inset:.1}px"));
            }
        }
        // Grant duration items must all remain visible inside .grant-duration
        if let Some(gd_id) = find_visible_by_class(&session, "grant-duration") {
            if let Some(gdr) = node_rect(&session, gd_id) {
                let items = find_all_part_within(&session, gd_id, "item");
                if items.len() < 5 {
                    component_issues.push(format!(".grant-duration expected 5 items, got {}", items.len()));
                }
                for item_id in items {
                    if let Some(ir) = node_rect(&session, item_id) {
                        if ir.w < 16.0 || ir.h < 20.0 || ir.right() > gdr.right() + 2.0 || ir.x < gdr.x - 2.0 {
                            clipping.push(format!("grant-duration item ({:.1},{:.1},{:.1}x{:.1}) outside container ({:.1}..{:.1})", ir.x, ir.y, ir.w, ir.h, gdr.x, gdr.right()));
                        }
                    }
                }
            }
        }
        if is_connect {
            if find_visible_by_class(&session, "scope-list").is_none() {
                component_issues.push("Connect prompt missing visible .scope-list".into());
            }
            if find_visible_by_class(&session, "grant-duration").is_none() {
                component_issues.push("Connect prompt missing visible .grant-duration".into());
            }
        }
        if spec.name.ends_with("action-autopay") {
            if find_visible_by_class(&session, "auto-pay-params").is_none() {
                component_issues.push("Auto-pay expanded prompt missing visible .auto-pay-params".into());
            }
        }
        if spec.prompt == "connect-monthly-cap" {
            if find_visible_by_class(&session, "auto-pay-cap-note").is_none() {
                component_issues.push("Monthly cap Connect prompt missing visible .auto-pay-cap-note".into());
            }
            if find_visible_by_class(&session, "auto-pay-params").is_some() {
                component_issues.push("Monthly cap Connect prompt should hide .auto-pay-params".into());
            }
        }
        if spec.prompt == "item-transfer" {
            if find_visible_by_class(&session, "permission-item-preview").is_none() {
                component_issues.push("Item transfer prompt missing visible .permission-item-preview".into());
            }
            if find_visible_by_class(&session, "auto-pay").is_some() {
                component_issues.push("Item transfer prompt must NOT show .auto-pay".into());
            }
        }
        if is_mint {
            if find_visible_by_class(&session, "permission-item-preview").is_none() {
                component_issues.push("Mint token prompt missing visible .permission-item-preview".into());
            }
            if find_visible_button_by_text(&session, "Approve").is_none() {
                component_issues.push("Mint token prompt missing 'Approve' button".into());
            }
        }
    } else {
        if handcash_app::brc100_native::current_pending_permission().is_some() {
            component_issues.push("pending permission was not cleared after Approve/Deny click".into());
        }
        if let Some(ref tone) = spec.expect_toast {
            match find_visible_by_class(&session, "bsv-toast-cover") {
                Some(tid) => {
                    let actual_tone = session.tree.get(tid).and_then(|n| n.attr("data-tone"));
                    if actual_tone != Some(tone.as_str()) {
                        component_issues.push(format!(".bsv-toast-cover data-tone={actual_tone:?}, expected {tone}"));
                    }
                }
                None => component_issues.push(format!("missing visible .bsv-toast-cover ({tone}) after Approve")),
            }
        }
        if spec.expect_idle && !is_compact {
            if let Some(sid) = find_by_scope(&session, "dashboard-side") {
                let st = session.tree.get(sid).and_then(|n| n.attr("data-aeon-state"));
                if st != Some("idle") {
                    component_issues.push(format!("dashboard-side state={st:?} after Deny, expected idle"));
                }
            }
        }
    }

    if !frame_has_variance(&frame) {
        visual_issues.push("rendered PNG appears blank or single-color".into());
    }

    let state_json = json!({
        "declared": { "about": spec.about, "fixture": spec.name, "theme": theme, "width": width, "height": height },
        "layout": {
            "total_nodes": total_nodes,
            "mount_ms": (mount_ms * 100.0).round() / 100.0,
            "paint_ms": (paint_ms * 100.0).round() / 100.0,
            "nav_errors": nav_errors,
            "overflows": overflows,
            "clipping": clipping,
            "overlaps": overlaps,
            "collapsed": collapsed,
            "occlusions": occlusions,
            "misalignments": misalignments,
            "visual_issues": visual_issues,
            "component_issues": component_issues,
            "rects": {
                "permission_modal": find_visible_by_class(&session, "permission-modal").and_then(|id| node_rect(&session, id)).map(|r| r.to_json()),
                "permission_side_panel": find_visible_by_class(&session, "permission-side-panel").and_then(|id| node_rect(&session, id)).map(|r| r.to_json()),
                "compact_only_permission": find_visible_by_class(&session, "compact-only-permission").and_then(|id| node_rect(&session, id)).map(|r| r.to_json()),
                "permission_request_actions": find_visible_by_class(&session, "permission-request-actions").and_then(|id| node_rect(&session, id)).map(|r| r.to_json()),
                "wallet_nav_bar": find_visible_by_class(&session, "wallet-nav-bar").and_then(|id| node_rect(&session, id)).map(|r| r.to_json()),
                "bsv_toast_cover": find_visible_by_class(&session, "bsv-toast-cover").and_then(|id| node_rect(&session, id)).map(|r| r.to_json()),
            }
        }
    });
    let state_path = out_dir.join(format!("{base_name}.state.json"));
    std::fs::write(&state_path, serde_json::to_string_pretty(&state_json).unwrap())
        .map_err(|e| format!("write state.json failed: {e}"))?;
    handcash_app::brc100_native::cancel_all_pending_permissions();
    let _ = std::fs::remove_dir_all(&temp_dir);

    Ok(ScreenShotEval {
        fixture: spec.name.clone(),
        theme: theme.to_string(),
        width,
        mount_ms,
        paint_ms,
        total_nodes,
        nav_errors,
        overflows,
        clipping,
        overlaps,
        collapsed,
        occlusions,
        misalignments,
        visual_issues,
        component_issues,
        frame,
    })
}

// ============================================================================
// Pure-Rust AeonTree Onboarding RSI audit (`--group onboarding`)
// ============================================================================

#[derive(Debug, Deserialize)]
struct OnboardingFixtureFile {
    group: String,
    themes: Vec<String>,
    widths: Vec<u32>,
    #[serde(default = "default_height")]
    height: u32,
    fixtures: Vec<OnboardingFixtureSpec>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OnboardingFixtureSpec {
    name: String,
    about: String,
    screen: String,
    #[serde(default)]
    has_vault: bool,
    expected_scope: String,
    expected_state: String,
    #[serde(default)]
    expect_alert: bool,
    #[serde(default)]
    expect_labels: bool,
    #[serde(default)]
    expect_phrase_grid: bool,
    #[serde(default)]
    expect_phrase_words: Option<usize>,
    #[serde(default)]
    expect_service_count: Option<usize>,
    #[serde(default)]
    expect_restore_tabs: bool,
    #[serde(default)]
    expect_unlock_progress: bool,
    #[serde(default)]
    expect_qr: bool,
}

fn srgb_channel_to_linear(c: u8) -> f64 {
    let s = c as f64 / 255.0;
    if s <= 0.03928 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    }
}

fn pixel_rel_luminance(px: [u8; 4]) -> f64 {
    0.2126 * srgb_channel_to_linear(px[0])
        + 0.7152 * srgb_channel_to_linear(px[1])
        + 0.0722 * srgb_channel_to_linear(px[2])
}

/// Estimate WCAG peak-text vs background contrast ratio inside a box (p99 vs p01 luminance).
fn frame_box_contrast_ratio(frame: &RenderedFrame, r: RectBox) -> Option<f64> {
    let x0 = (r.x.max(0.0).floor() as u32).min(frame.width);
    let y0 = (r.y.max(0.0).floor() as u32).min(frame.height);
    let x1 = (r.right().ceil() as u32).min(frame.width);
    let y1 = (r.bottom().ceil() as u32).min(frame.height);
    if x1 <= x0 + 2 || y1 <= y0 + 2 {
        return None;
    }
    let mut lums: Vec<f64> = Vec::with_capacity(((x1 - x0) * (y1 - y0)) as usize);
    for y in (y0 + 1)..(y1 - 1) {
        for x in (x0 + 1)..(x1 - 1) {
            if let Some(px) = frame.pixel(x, y) {
                lums.push(pixel_rel_luminance(px));
            }
        }
    }
    if lums.len() < 16 {
        return None;
    }
    lums.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let lo = lums[lums.len() / 100];
    let hi = lums[(lums.len() * 99 / 100).min(lums.len() - 1)];
    Some((hi + 0.05) / (lo + 0.05))
}

fn tree_node_rect(session: &aeon_native::AeonTreeSession, id: NodeId) -> Option<RectBox> {
    let r = session.layout.get(id)?.abs_rect;
    Some(RectBox { x: r.x, y: r.y, w: r.width, h: r.height })
}

fn tree_is_ignorable_node(session: &aeon_native::AeonTreeSession, id: NodeId) -> bool {
    let Some(node) = session.tree.get(id) else { return true; };
    if matches!(node.tag(), Some("style" | "script" | "head" | "meta" | "link")) {
        return true;
    }
    for anc in session.tree.ancestors(id) {
        if let Some(an) = session.tree.get(anc) {
            if matches!(an.tag(), Some("style" | "script")) || an.attr("hidden").is_some() {
                return true;
            }
        }
    }
    node.attr("hidden").is_some()
}

fn tree_find_all_class(session: &aeon_native::AeonTreeSession, cls: &str) -> Vec<NodeId> {
    session
        .tree
        .nodes
        .iter()
        .flatten()
        .filter(|n| n.attr("class").is_some_and(|c| c.split_whitespace().any(|t| t == cls)))
        .map(|n| n.id)
        .collect()
}

fn tree_find_by_scope(session: &aeon_native::AeonTreeSession, scope: &str) -> Option<NodeId> {
    session
        .tree
        .nodes
        .iter()
        .flatten()
        .find(|n| n.attr("data-aeon-scope") == Some(scope))
        .map(|n| n.id)
}

fn run_onboarding_audit(
    fixture_dir: &Path,
    out_dir: &Path,
    fixture_filter: Option<&str>,
) -> Result<(), String> {
    let path = fixture_dir.join("onboarding.json");
    let raw = std::fs::read_to_string(&path)
        .map_err(|e| format!("read {} failed: {e}", path.display()))?;
    let file: OnboardingFixtureFile = serde_json::from_str(&raw)
        .map_err(|e| format!("parse onboarding.json failed: {e}"))?;

    let mut renderer =
        HeadlessRenderer::new().map_err(|e| format!("HeadlessRenderer::new failed: {e}"))?;

    let mut evals: Vec<ScreenShotEval> = Vec::new();
    for spec in &file.fixtures {
        if let Some(f) = fixture_filter {
            if !spec.name.starts_with(f) && f != file.group {
                continue;
            }
        }
        for theme in &file.themes {
            for &width in &file.widths {
                let ev = eval_onboarding_shot(
                    &mut renderer,
                    spec,
                    theme,
                    width,
                    file.height,
                    out_dir,
                )?;
                eprintln!(
                    "[rsi-onboarding] {} --{}--{}  nodes={} ovf={} clip={} ovlp={} coll={} align={} vis={} comp={}",
                    ev.fixture,
                    ev.theme,
                    ev.width,
                    ev.total_nodes,
                    ev.overflows.len(),
                    ev.clipping.len(),
                    ev.overlaps.len(),
                    ev.collapsed.len(),
                    ev.misalignments.len(),
                    ev.visual_issues.len(),
                    ev.component_issues.len(),
                );
                evals.push(ev);
            }
        }
    }

    let mut total_ovf = 0usize;
    let mut total_clip = 0usize;
    let mut total_ovlp = 0usize;
    let mut total_coll = 0usize;
    let mut total_align = 0usize;
    let mut total_vis = 0usize;
    let mut total_comp = 0usize;
    let mut shots_json = Map::new();
    for ev in &evals {
        total_ovf += ev.overflows.len();
        total_clip += ev.clipping.len();
        total_ovlp += ev.overlaps.len();
        total_coll += ev.collapsed.len();
        total_align += ev.misalignments.len();
        total_vis += ev.visual_issues.len();
        total_comp += ev.component_issues.len();
        let key = format!("{}--{}--{}", ev.fixture, ev.theme, ev.width);
        shots_json.insert(
            key,
            json!({
                "fixture": ev.fixture,
                "theme": ev.theme,
                "width": ev.width,
                "mount_ms": (ev.mount_ms * 100.0).round() / 100.0,
                "paint_ms": (ev.paint_ms * 100.0).round() / 100.0,
                "total_nodes": ev.total_nodes,
                "issues_total": ev.total_issues(),
                "overflows": ev.overflows,
                "clipping": ev.clipping,
                "overlaps": ev.overlaps,
                "collapsed": ev.collapsed,
                "misalignments": ev.misalignments,
                "visual_issues": ev.visual_issues,
                "component_issues": ev.component_issues,
            }),
        );
    }
    let total_all = total_ovf + total_clip + total_ovlp + total_coll + total_align + total_vis + total_comp;
    let scorecard = json!({
        "group": "onboarding",
        "total_shots": evals.len(),
        "metrics": {
            "total_issues": total_all,
            "overflows": total_ovf,
            "clipping": total_clip,
            "overlaps": total_ovlp,
            "collapsed": total_coll,
            "misalignments": total_align,
            "visual_issues": total_vis,
            "component_issues": total_comp,
        },
        "ratchets": {
            "overflows": { "actual": total_ovf, "max": 0, "pass": total_ovf == 0 },
            "clipping": { "actual": total_clip, "max": 0, "pass": total_clip == 0 },
            "overlaps": { "actual": total_ovlp, "max": 0, "pass": total_ovlp == 0 },
            "collapsed": { "actual": total_coll, "max": 0, "pass": total_coll == 0 },
            "misalignments": { "actual": total_align, "max": 0, "pass": total_align == 0 },
            "visual_issues": { "actual": total_vis, "max": 0, "pass": total_vis == 0 },
            "component_issues": { "actual": total_comp, "max": 0, "pass": total_comp == 0 },
        },
        "shots": shots_json,
    });
    let scorecard_path = out_dir.join("scorecard.json");
    std::fs::write(
        &scorecard_path,
        serde_json::to_string_pretty(&scorecard).unwrap(),
    )
    .map_err(|e| format!("write scorecard failed: {e}"))?;
    eprintln!(
        "[rsi-onboarding] wrote {} ({} shots, total_issues={total_all})",
        scorecard_path.display(),
        evals.len()
    );
    Ok(())
}

fn eval_onboarding_shot(
    renderer: &mut HeadlessRenderer,
    spec: &OnboardingFixtureSpec,
    theme: &str,
    width: u32,
    height: u32,
    out_dir: &Path,
) -> Result<ScreenShotEval, String> {
    use aeon_native::AeonTreeHost;
    use handcash_app::machines::{
        AuthFormMode, FiatCode, OnboardBackupMode, OnboardProtectMode, OnboardRoute, OnboardStep,
    };
    use handcash_app::native_ui::auth::KeysBackupKind;
    use handcash_app::native_ui::{HandCashTreeApp, OnboardingRsiSeed};
    use handcash_app::scan_login::{ScanLoginEndReason, ScanLoginPhase};
    use handcash_app::startup::StartupPhase;
    use handcash_app::state::AcceptedCoins;
    use handcash_machines::history_recovery::{HistoryRecoveryState, HistoryRestoreStage};

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let safe_name = spec.name.replace('/', "--");
    let temp_dir = std::env::temp_dir().join(format!(
        "hc-rsi-onb-{safe_name}-{theme}-{width}-{}-{nanos}",
        std::process::id()
    ));
    let pref = if theme == "dark" {
        AppearancePreference::Dark
    } else {
        AppearancePreference::Light
    };

    let t_mount = Instant::now();
    let app = match spec.screen.as_str() {
        "bootstrap-loading" => {
            let (_tx, rx) = tokio::sync::watch::channel(StartupPhase::Loading {
                label: "Opening wallet storage…",
                step: 1,
                total: 3,
            });
            let mut a = HandCashTreeApp::from_startup_rx(rx);
            a.set_appearance(pref);
            a
        }
        "bootstrap-error" => {
            let (_tx, rx) = tokio::sync::watch::channel(StartupPhase::Failed(
                "Could not open wallet storage: disk full".into(),
            ));
            let mut a = HandCashTreeApp::from_startup_rx(rx);
            a.set_appearance(pref);
            a
        }
        _ => {
            let svc = AppServices::open_in(temp_dir.clone(), false)?;
            svc.save_appearance(pref);
            let is_post_import = spec.screen.starts_with("post-import-");
            if is_post_import {
                let (summary, _phrase) = svc.create_vault("alice", "CorrectHorse123", "main")?;
                let key = format!(
                    "handcash.brc100.claimedHandle:wallet:{}:{}:{}",
                    summary.chain,
                    summary.account_index,
                    summary.identity_key.to_ascii_lowercase()
                );
                let payload = json!({
                    "handle": "alice",
                    "display": "$alice",
                    "identityKey": summary.identity_key,
                });
                svc.durable.set(&key, &payload.to_string(), false);
                let scope = handcash_app::legacy_import::AccountScope::from_summary(&summary);
                let imp_sk = handcash_primitives::keys::SecretKeyBytes::from_bytes([0x55; 32])
                    .map_err(|e| format!("seed legacy key failed: {e}"))?;
                let imp_addr = imp_sk
                    .p2pkh_address(false)
                    .map_err(|e| format!("seed legacy address failed: {e}"))?;
                let scanned = spec.screen != "post-import-banner-unscanned";
                handcash_app::legacy_import::save_source_for_account(
                    &svc,
                    &scope,
                    handcash_app::legacy_import::StoredLegacySource {
                        id: "legacy-hc-1".into(),
                        kind: handcash_app::ui_helpers::ImportSourceKind::HandCash,
                        label: "Old HandCash".into(),
                        handle: Some("alice".into()),
                        testnet: false,
                        created_at: 1_735_689_600_000,
                        updated_at: 1_735_689_601_000,
                        js_secret: None,
                        keys: vec![handcash_app::legacy_import::DerivedLegacyKey {
                            address: imp_addr.clone(),
                            privkey: imp_sk,
                            path: "m/0/0".into(),
                        }],
                        handcash_shares: None,
                        cash_utxos: if scanned {
                            vec![handcash_app::legacy_import::LegacyUtxo {
                                txid: "aa".repeat(32),
                                vout: 0,
                                satoshis: 12_500,
                                address: imp_addr,
                                locking_script_hex: None,
                            }]
                        } else {
                            Vec::new()
                        },
                        item_utxos: Vec::new(),
                        cached_cash_sats: if scanned { 12_500 } else { 0 },
                        cached_item_count: if scanned { 2 } else { 0 },
                        has_scan: scanned,
                        scan_complete: scanned,
                        scan_error: None,
                        last_sweep_txid: None,
                        last_sweep_summary: None,
                        checkpoint: Default::default(),
                    },
                )?;
            } else if spec.has_vault {
                let _ = svc.create_vault("alice", "CorrectHorse123", "main")?;
                let _ = svc.lock();
            }
            let mut a = HandCashTreeApp::with_services(svc);
            a.set_appearance(pref);
            let sample_phrase = "void come effort suffer camp survey warrior heavy shoot primary clutch crush open amazing screen patrol group space point ten exist slush involve unfold".to_string();
            let sample_brc140 = {
                let split = handcash_primitives::brc140::create_brc140_shares(
                    "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f",
                    2,
                    3,
                )
                .expect("deterministic sample BRC-140 shares");
                handcash_primitives::brc140::Brc140IssuedSet {
                    threshold: split.threshold,
                    total_shares: split.total_shares,
                    shares: split.shares.clone(),
                    integrity: split.integrity.clone(),
                    issued_at: 1_735_689_600_000,
                    origin: "issued".into(),
                }
            };
            let sample_qr = "{\"kind\":\"handcash-scan-login\",\"v\":1,\"urls\":[\"http://127.0.0.1:41234\"],\"loginKey\":\"0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798\",\"secret\":\"00112233445566778899aabbccddeeff\",\"label\":\"HandCash Desktop\",\"expiresAt\":4102444800000}".to_string();
            let seed = match spec.screen.as_str() {
                "welcome" => OnboardingRsiSeed {
                    mode: Some(AuthFormMode::Entry),
                    force_locked: true,
                    ..Default::default()
                },
                "welcome-existing" => OnboardingRsiSeed {
                    mode: Some(AuthFormMode::Entry),
                    force_locked: true,
                    ..Default::default()
                },
                "migration" => OnboardingRsiSeed {
                    mode: Some(AuthFormMode::Migration),
                    force_locked: true,
                    ..Default::default()
                },
                "create" => OnboardingRsiSeed {
                    mode: Some(AuthFormMode::Create),
                    force_locked: true,
                    ..Default::default()
                },
                "create-error" => OnboardingRsiSeed {
                    mode: Some(AuthFormMode::Create),
                    handle: Some("alice".into()),
                    error: Some("Wallet creation failed — please try again.".into()),
                    force_locked: true,
                    ..Default::default()
                },
                "backup" => OnboardingRsiSeed {
                    mode: Some(AuthFormMode::Create),
                    pending_backup_phrase: Some(sample_phrase),
                    pending_backup_copied: false,
                    force_locked: true,
                    ..Default::default()
                },
                "backup-copied" => OnboardingRsiSeed {
                    mode: Some(AuthFormMode::Create),
                    pending_backup_phrase: Some(sample_phrase),
                    backup_kind: Some(KeysBackupKind::Phrase),
                    pending_backup_copied: true,
                    force_locked: true,
                    ..Default::default()
                },
                "backup-error" => OnboardingRsiSeed {
                    mode: Some(AuthFormMode::Create),
                    pending_backup_phrase: Some(sample_phrase),
                    backup_kind: Some(KeysBackupKind::Phrase),
                    pending_backup_copied: false,
                    error: Some("Copy or save your recovery phrase first, or choose 'I'll do this later'.".into()),
                    force_locked: true,
                    ..Default::default()
                },
                "backup-slices" => OnboardingRsiSeed {
                    mode: Some(AuthFormMode::Create),
                    pending_backup_phrase: Some(sample_phrase),
                    backup_kind: Some(KeysBackupKind::Split),
                    brc140_set: Some(sample_brc140),
                    saved_slices: vec![0],
                    force_locked: true,
                    ..Default::default()
                },
                "services" => OnboardingRsiSeed {
                    onboard_step: Some((OnboardRoute::Create, OnboardStep::Services)),
                    force_locked: true,
                    ..Default::default()
                },
                "backup-options" => OnboardingRsiSeed {
                    onboard_step: Some((OnboardRoute::Create, OnboardStep::BackupOptions)),
                    backup_option: Some(OnboardBackupMode::HandCash),
                    force_locked: true,
                    ..Default::default()
                },
                "backup-options-local" => OnboardingRsiSeed {
                    onboard_step: Some((OnboardRoute::Create, OnboardStep::BackupOptions)),
                    backup_option: Some(OnboardBackupMode::LocalOnly),
                    force_locked: true,
                    ..Default::default()
                },
                "accept" => OnboardingRsiSeed {
                    onboard_step: Some((OnboardRoute::Create, OnboardStep::Accept)),
                    accept_coins: Some(AcceptedCoins::Bitcoin),
                    force_locked: true,
                    ..Default::default()
                },
                "fiat" => OnboardingRsiSeed {
                    onboard_step: Some((OnboardRoute::Create, OnboardStep::Fiat)),
                    fiat_code: Some(FiatCode::Usd),
                    force_locked: true,
                    ..Default::default()
                },
                "protect" => OnboardingRsiSeed {
                    onboard_step: Some((OnboardRoute::Create, OnboardStep::Protect)),
                    protect_mode: Some(OnboardProtectMode::None),
                    protect_none_allowed: Some(true),
                    force_locked: true,
                    ..Default::default()
                },
                "protect-password" => OnboardingRsiSeed {
                    onboard_step: Some((OnboardRoute::Create, OnboardStep::Protect)),
                    protect_mode: Some(OnboardProtectMode::Password),
                    protect_none_allowed: Some(true),
                    force_locked: true,
                    ..Default::default()
                },
                "history-found" => OnboardingRsiSeed {
                    onboard_step: Some((OnboardRoute::Restore, OnboardStep::History)),
                    history_state: Some(HistoryRecoveryState::Found),
                    history_bytes: Some(262_144),
                    force_locked: true,
                    ..Default::default()
                },
                "history-restoring" => OnboardingRsiSeed {
                    onboard_step: Some((OnboardRoute::Restore, OnboardStep::History)),
                    history_state: Some(HistoryRecoveryState::Restoring(HistoryRestoreStage::Merge)),
                    history_bytes: Some(262_144),
                    force_locked: true,
                    ..Default::default()
                },
                "history-legacy" => OnboardingRsiSeed {
                    onboard_step: Some((OnboardRoute::Restore, OnboardStep::History)),
                    history_state: Some(HistoryRecoveryState::Legacy),
                    history_bytes: Some(131_072),
                    force_locked: true,
                    ..Default::default()
                },
                "unlock-holding-blocked" => OnboardingRsiSeed {
                    mode: Some(AuthFormMode::Unlock),
                    unlock_holding_blocked: true,
                    force_locked: true,
                    ..Default::default()
                },
                "restore" => OnboardingRsiSeed {
                    mode: Some(AuthFormMode::Phrase),
                    force_locked: true,
                    ..Default::default()
                },
                "restore-shares" => OnboardingRsiSeed {
                    mode: Some(AuthFormMode::Shares),
                    force_locked: true,
                    ..Default::default()
                },
                "restore-key" => OnboardingRsiSeed {
                    mode: Some(AuthFormMode::Key),
                    force_locked: true,
                    ..Default::default()
                },
                "restore-error" => OnboardingRsiSeed {
                    mode: Some(AuthFormMode::Phrase),
                    handle: Some("alice".into()),
                    mnemonic: Some("not a valid recovery phrase".into()),
                    error: Some("Recovery phrase must be 12 or 24 valid BIP-39 words.".into()),
                    force_locked: true,
                    ..Default::default()
                },
                "unlock" => OnboardingRsiSeed {
                    mode: Some(AuthFormMode::Unlock),
                    force_locked: true,
                    ..Default::default()
                },
                "unlock-error" => OnboardingRsiSeed {
                    mode: Some(AuthFormMode::Unlock),
                    password: Some("WrongPass123".into()),
                    error: Some("Wrong password. Check your password and try again.".into()),
                    force_locked: true,
                    ..Default::default()
                },
                "unlock-opening" => OnboardingRsiSeed {
                    mode: Some(AuthFormMode::Unlock),
                    unlock_opening: true,
                    force_locked: true,
                    ..Default::default()
                },
                "unlock-device" => OnboardingRsiSeed {
                    mode: Some(AuthFormMode::Unlock),
                    unlock_awaiting_device: true,
                    force_locked: true,
                    ..Default::default()
                },
                "qr-preparing" => OnboardingRsiSeed {
                    mode: Some(AuthFormMode::Signin),
                    scan_phase: Some(ScanLoginPhase::Idle),
                    force_locked: true,
                    ..Default::default()
                },
                "qr-scan" => OnboardingRsiSeed {
                    mode: Some(AuthFormMode::Signin),
                    scan_phase: Some(ScanLoginPhase::Scan {
                        qr_text: sample_qr,
                        expires_at: 4102444800000,
                    }),
                    force_locked: true,
                    ..Default::default()
                },
                "qr-comparing" => OnboardingRsiSeed {
                    mode: Some(AuthFormMode::Signin),
                    scan_phase: Some(ScanLoginPhase::ScanComparing {
                        code: "482917".into(),
                        approver_label: "Alice's iPhone".into(),
                    }),
                    force_locked: true,
                    ..Default::default()
                },
                "qr-confirmed" => OnboardingRsiSeed {
                    mode: Some(AuthFormMode::Signin),
                    scan_phase: Some(ScanLoginPhase::ScanConfirmed {
                        approver_label: "Alice's iPhone".into(),
                    }),
                    force_locked: true,
                    ..Default::default()
                },
                "qr-installing" => OnboardingRsiSeed {
                    mode: Some(AuthFormMode::Signin),
                    scan_phase: Some(ScanLoginPhase::Restoring),
                    force_locked: true,
                    ..Default::default()
                },
                "qr-ended" => OnboardingRsiSeed {
                    mode: Some(AuthFormMode::Signin),
                    scan_phase: Some(ScanLoginPhase::Ended {
                        reason: ScanLoginEndReason::Expired,
                    }),
                    force_locked: true,
                    ..Default::default()
                },
                "qr-error" => OnboardingRsiSeed {
                    mode: Some(AuthFormMode::Signin),
                    scan_phase: Some(ScanLoginPhase::Error {
                        message: "Could not reach the sign-in relay. Check your connection and try again.".into(),
                    }),
                    force_locked: true,
                    ..Default::default()
                },
                "post-import-banner-unscanned" | "post-import-banner-ready" => OnboardingRsiSeed {
                    force_locked: false,
                    ..Default::default()
                },
                "post-import-sweep-panel" => OnboardingRsiSeed {
                    force_locked: false,
                    open_legacy_import: true,
                    ..Default::default()
                },
                "post-import-sweep-confirm" => OnboardingRsiSeed {
                    force_locked: false,
                    open_legacy_import: true,
                    pending_coin_sweep_confirm: Some((
                        "legacy-hc-1".into(),
                        "Old HandCash".into(),
                        12_500,
                    )),
                    ..Default::default()
                },
                other => return Err(format!("unknown onboarding fixture screen: {other}")),
            };
            a.seed_onboarding_rsi(seed);
            a
        }
    };

    let mut host = AeonTreeHost::new(app, width as f32, height as f32);
    let mount_ms = t_mount.elapsed().as_secs_f64() * 1000.0;

    let t_paint = Instant::now();
    let _ = host.session.paint_scene();
    let paint_ms = t_paint.elapsed().as_secs_f64() * 1000.0;
    let painted_images = host.session.painted_images().to_vec();

    let frame = renderer
        .render_tree_session(&mut host.session, HeadlessRenderOptions::default())
        .map_err(|e| format!("headless render failed: {e}"))?;

    let base_name = format!("{safe_name}--{theme}--{width}");
    let png_path = out_dir.join(format!("{base_name}.png"));
    frame
        .save_png(&png_path)
        .map_err(|e| format!("save_png failed: {e}"))?;

    let session = &host.session;
    let total_nodes = session.tree.nodes.iter().flatten().count();
    let mut overflows: Vec<String> = Vec::new();
    let mut clipping: Vec<String> = Vec::new();
    let mut overlaps: Vec<String> = Vec::new();
    let mut collapsed: Vec<String> = Vec::new();
    let mut misalignments: Vec<String> = Vec::new();
    let mut visual_issues: Vec<String> = Vec::new();
    let mut component_issues: Vec<String> = Vec::new();

    // 1. Viewport bounds / overflow checks
    for node in session.tree.nodes.iter().flatten() {
        if tree_is_ignorable_node(session, node.id) {
            continue;
        }
        let Some(rect) = tree_node_rect(session, node.id) else {
            continue;
        };
        if !rect.is_valid() || rect.w <= 0.0 || rect.h <= 0.0 {
            continue;
        }
        if rect.right() > width as f32 + 2.0 {
            overflows.push(format!(
                "{}.{} right={:.1} > {width}",
                node.tag().unwrap_or("text"),
                node.attr("class").unwrap_or(""),
                rect.right()
            ));
        }
        if rect.x < -2.0 {
            overflows.push(format!(
                "{}.{} x={:.1} < 0",
                node.tag().unwrap_or("text"),
                node.attr("class").unwrap_or(""),
                rect.x
            ));
        }
        let in_v_scroller = session.tree.ancestors(node.id).into_iter().any(|anc| {
            session
                .tree
                .get(anc)
                .is_some_and(|n| n.scroll.max_scroll_y() > 0.0)
        });
        if !in_v_scroller && rect.bottom() > height as f32 + 2.0 {
            clipping.push(format!(
                "{}.{} bottom={:.1} > {height}",
                node.tag().unwrap_or("text"),
                node.attr("class").unwrap_or(""),
                rect.bottom()
            ));
        }
        if !in_v_scroller && rect.y < -2.0 {
            clipping.push(format!(
                "{}.{} y={:.1} < 0",
                node.tag().unwrap_or("text"),
                node.attr("class").unwrap_or(""),
                rect.y
            ));
        }
    }

    // 2. Centering & edge padding check on .auth-shell-content (auth-shell screens only)
    let content_rect = tree_find_all_class(session, "auth-shell-content")
        .into_iter()
        .next()
        .and_then(|id| tree_node_rect(session, id));
    if spec.expected_scope == "auth-shell" {
        if let Some(cr) = content_rect {
            let left_inset = cr.x;
            let right_inset = width as f32 - cr.right();
            if (left_inset - right_inset).abs() > 6.0 {
                misalignments.push(format!(
                    ".auth-shell-content not centered horizontally: left={left_inset:.1}px right={right_inset:.1}px"
                ));
            }
            if left_inset < 12.0 || right_inset < 12.0 {
                misalignments.push(format!(
                    ".auth-shell-content cramped against viewport edge: left={left_inset:.1}px right={right_inset:.1}px"
                ));
            }
        } else {
            component_issues.push("missing .auth-shell-content container".into());
        }
    }

    // 3. Interactive controls: touch target height & pairwise overlap
    let mut interactive_rects: Vec<(String, RectBox)> = Vec::new();
    for node in session.tree.nodes.iter().flatten() {
        let Some(tag) = node.tag() else { continue; };
        if !matches!(tag, "button" | "input" | "textarea") {
            continue;
        }
        if tree_is_ignorable_node(session, node.id) {
            continue;
        }
        let label = node
            .attr("aria-label")
            .or_else(|| node.attr("class"))
            .unwrap_or(tag)
            .to_string();
        match tree_node_rect(session, node.id) {
            Some(r) => {
                if r.w < 20.0 || r.h < 28.0 {
                    collapsed.push(format!("{tag}({label}) too small: {:.1}x{:.1}", r.w, r.h));
                }
                interactive_rects.push((format!("{tag}({label})"), r));
            }
            None => collapsed.push(format!("{tag}({label}) missing layout rect")),
        }
    }
    for i in 0..interactive_rects.len() {
        for j in (i + 1)..interactive_rects.len() {
            let (ref a_lbl, a_r) = interactive_rects[i];
            let (ref b_lbl, b_r) = interactive_rects[j];
            if a_r.overlaps(&b_r, 1.5) {
                overlaps.push(format!("{a_lbl} overlaps {b_lbl}"));
            }
        }
    }

    // 4. Visual / theme / contrast checks
    if !frame_has_variance(&frame) {
        visual_issues.push("rendered frame is blank or single-color".into());
    }
    let bg_luma = frame_border_luma(&frame);
    if theme == "dark" && bg_luma > 70.0 {
        visual_issues.push(format!("dark theme background too bright (luma={bg_luma:.1})"));
    }
    if theme == "light" && bg_luma < 175.0 {
        visual_issues.push(format!("light theme background too dark (luma={bg_luma:.1})"));
    }

    // Error alert contrast check
    let mut alert_contrast: Option<f64> = None;
    if spec.expect_alert {
        let alert_node = session
            .tree
            .nodes
            .iter()
            .flatten()
            .find(|n| n.attr("role") == Some("alert"))
            .map(|n| n.id);
        match alert_node {
            Some(aid) => {
                if let Some(ar) = tree_node_rect(session, aid) {
                    if let Some(cr) = frame_box_contrast_ratio(&frame, ar) {
                        alert_contrast = Some(cr);
                        if cr < 4.5 {
                            visual_issues.push(format!(
                                "alert contrast ratio {cr:.2}:1 < 4.5:1 (WCAG AA)"
                            ));
                        }
                    }
                }
            }
            None => component_issues.push("expected role='alert' error banner".into()),
        }
    }

    // Pairing code contrast check
    if spec.screen == "qr-comparing" {
        if let Some(cid) = tree_find_all_class(session, "scan-login-code").into_iter().next() {
            if let Some(cr_box) = tree_node_rect(session, cid) {
                if let Some(ratio) = frame_box_contrast_ratio(&frame, cr_box) {
                    if ratio < 4.5 {
                        visual_issues.push(format!(
                            "pairing code contrast {ratio:.2}:1 < 4.5:1"
                        ));
                    }
                }
            }
        }
    }

    // QR check
    if spec.expect_qr {
        let qr_img = tree_find_all_class(session, "scan-login-qr-img").into_iter().next();
        match qr_img {
            Some(qid) => {
                if !painted_images.iter().any(|(nid, _, _)| *nid == qid) {
                    visual_issues.push("QR image missing from painted_images".into());
                }
                if let Some(qr) = tree_node_rect(session, qid) {
                    if qr.w < 160.0 || qr.h < 160.0 {
                        visual_issues.push(format!("QR image too small: {:.1}x{:.1}", qr.w, qr.h));
                    }
                }
            }
            None => component_issues.push("missing .scan-login-qr-img".into()),
        }
    }

    // 5. Aeon conventions, semantics, accessibility & copy checks
    match tree_find_by_scope(session, &spec.expected_scope) {
        Some(sid) => {
            let actual_state = session.tree.get(sid).and_then(|n| n.attr("data-aeon-state"));
            if actual_state != Some(spec.expected_state.as_str()) {
                component_issues.push(format!(
                    "scope '{}' state={actual_state:?}, expected {:?}",
                    spec.expected_scope, spec.expected_state
                ));
            }
        }
        None => component_issues.push(format!("missing data-aeon-scope='{}'", spec.expected_scope)),
    }

    if spec.expect_labels {
        let input_count = session
            .tree
            .nodes
            .iter()
            .flatten()
            .filter(|n| matches!(n.tag(), Some("input" | "textarea")) && !tree_is_ignorable_node(session, n.id))
            .count();
        let label_count = session
            .tree
            .nodes
            .iter()
            .flatten()
            .filter(|n| n.tag() == Some("label") && !tree_is_ignorable_node(session, n.id))
            .count();
        if input_count > 0 && label_count < input_count {
            component_issues.push(format!(
                "form has {input_count} inputs but only {label_count} visible <label> elements"
            ));
        }
    }

    if spec.expect_phrase_grid {
        let grid = tree_find_all_class(session, "recovery-phrase-grid");
        if grid.is_empty() {
            component_issues.push("backup phrase missing structured .recovery-phrase-grid word cells".into());
        }
    }

    if let Some(expected_words) = spec.expect_phrase_words {
        let actual_words = tree_find_all_class(session, "recovery-phrase-word").len();
        if actual_words != expected_words {
            component_issues.push(format!(
                "recovery phrase has {actual_words} words, expected {expected_words}"
            ));
        }
    }

    if let Some(expected_services) = spec.expect_service_count {
        let actual_services = tree_find_all_class(session, "onboard-service-row").len();
        if actual_services != expected_services {
            component_issues.push(format!(
                "services screen has {actual_services} service rows, expected {expected_services}"
            ));
        }
    }

    if spec.expect_restore_tabs {
        let tablist = session
            .tree
            .nodes
            .iter()
            .flatten()
            .any(|n| n.attr("role") == Some("tablist"));
        if !tablist {
            component_issues.push("restore screen missing role='tablist' method switcher (Phrase / Shares / Key)".into());
        }
    }

    if spec.expect_unlock_progress {
        let has_progress = session
            .tree
            .nodes
            .iter()
            .flatten()
            .any(|n| n.attr("role") == Some("progressbar") || n.attr("data-aeon-part") == Some("unlock-progress"));
        if !has_progress {
            component_issues.push("unlock progress state missing UnlockMachine progress projection".into());
        }
    }

    let has_jargon = session.tree.nodes.iter().flatten().any(|n| {
        !tree_is_ignorable_node(session, n.id)
            && n.text()
                .is_some_and(|t| t.contains("Aeon Native") || t.contains("aeon-native"))
    });
    if has_jargon {
        component_issues.push("user-facing copy mentions internal renderer name 'Aeon Native'".into());
    }

    let state_json = json!({
        "declared": {
            "about": spec.about,
            "fixture": spec.name,
            "theme": theme,
            "width": width,
            "height": height,
        },
        "layout": {
            "total_nodes": total_nodes,
            "mount_ms": (mount_ms * 100.0).round() / 100.0,
            "paint_ms": (paint_ms * 100.0).round() / 100.0,
            "bg_luma": (bg_luma * 10.0).round() / 10.0,
            "alert_contrast": alert_contrast.map(|v| (v * 100.0).round() / 100.0),
            "content_rect": content_rect.map(|r| r.to_json()),
            "overflows": overflows,
            "clipping": clipping,
            "overlaps": overlaps,
            "collapsed": collapsed,
            "misalignments": misalignments,
            "visual_issues": visual_issues,
            "component_issues": component_issues,
        },
    });
    let state_path = out_dir.join(format!("{base_name}.state.json"));
    std::fs::write(&state_path, serde_json::to_string_pretty(&state_json).unwrap())
        .map_err(|e| format!("write state.json failed: {e}"))?;
    let _ = std::fs::remove_dir_all(&temp_dir);

    Ok(ScreenShotEval {
        fixture: spec.name.clone(),
        theme: theme.to_string(),
        width,
        mount_ms,
        paint_ms,
        total_nodes,
        nav_errors: Vec::new(),
        overflows,
        clipping,
        overlaps,
        collapsed,
        occlusions: Vec::new(),
        misalignments,
        visual_issues,
        component_issues,
        frame,
    })
}

