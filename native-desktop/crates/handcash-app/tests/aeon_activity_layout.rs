#![cfg(feature = "aeon")]

use aeon_dioxus::use_aeon_machine;
use aeon_native::{AeonNativeSession, NodeId};
use dioxus::prelude::*;
use handcash_app::css_scope::{PLATFORM, ROOT_CLASSES, SCOPED_SHEETS};
use handcash_app::machines::{DisplayCurrency, FiatCode, NavChild, NavSection, ToastNotice};
use handcash_app::state::{
    AcceptedCoins, AccountProfileView, ActivityDisplayMeta, FxRates, SessionSummary, WalletSnapshot,
};
use handcash_app::theme::{
    build_theme_override_css, AppearancePreference, HandCashThemeProvider, ResolvedTheme,
};
use handcash_app::ui::dashboard::Dashboard;
use handcash_machines::app::AppMachine;
use handcash_storage::ActivityRow;
use std::collections::HashMap;
use std::sync::Arc;

const TINY_PNG_DATA_URI: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

fn sample_profile() -> SessionSummary {
    SessionSummary {
        handle: "alice".into(),
        chain: "main".into(),
        address: "1TestAddr0".into(),
        identity_key: format!("02{:064x}", 1),
        account_id: "main:02account0".into(),
        account_index: 0,
        toolbox_db_name: "wallet_0".into(),
        generation: 1,
        has_mnemonic: true,
        derivation: "bip44".into(),
    }
}

fn populated_activity_snapshot() -> WalletSnapshot {
    let now = handcash_app::state::now_ms();
    let mut rows = vec![
        ActivityRow {
            activity_id: "tx:bsv-in".into(),
            txid: Some("11".repeat(32)),
            kind: "receive".into(),
            direction: "in".into(),
            satoshis: 250_000,
            status: "confirmed".into(),
            title: "Received from $alice".into(),
            counterparty: Some("$alice".into()),
            app_origin: None,
            sort_ts_ms: now - 300_000,
        },
        ActivityRow {
            activity_id: "tx:bsv-out-long".into(),
            txid: Some("22".repeat(32)),
            kind: "send".into(),
            direction: "out".into(),
            satoshis: -125_000,
            status: "confirmed".into(),
            title: "Sent a very long description that overflows twenty eight chars easily".into(),
            counterparty: Some("1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa".into()),
            app_origin: None,
            sort_ts_ms: now - 900_000,
        },
        ActivityRow {
            activity_id: "tx:pending".into(),
            txid: Some("33".repeat(32)),
            kind: "send".into(),
            direction: "out".into(),
            satoshis: -5_000_000,
            status: "broadcasting".into(),
            title: "Sending to $bob".into(),
            counterparty: Some("$bob".into()),
            app_origin: None,
            sort_ts_ms: now - 5_000,
        },
        ActivityRow {
            activity_id: "tx:nft-batch".into(),
            txid: Some("44".repeat(32)),
            kind: "tx".into(),
            direction: "in".into(),
            satoshis: 0,
            status: "mined".into(),
            title: "2 Pixel Foxes".into(),
            counterparty: None,
            app_origin: None,
            sort_ts_ms: now - 7_200_000,
        },
        ActivityRow {
            activity_id: "tx:nft-art".into(),
            txid: Some("45".repeat(32)),
            kind: "tx".into(),
            direction: "in".into(),
            satoshis: 0,
            status: "mined".into(),
            title: "Pixel Fox #7".into(),
            counterparty: None,
            app_origin: None,
            sort_ts_ms: now - 9_200_000,
        },
        ActivityRow {
            activity_id: "tx:token-mint".into(),
            txid: Some("55".repeat(32)),
            kind: "mint-token".into(),
            direction: "in".into(),
            satoshis: 1,
            status: "mined".into(),
            title: "Minted REF".into(),
            counterparty: None,
            app_origin: None,
            sort_ts_ms: now - 86_400_000,
        },
        ActivityRow {
            activity_id: "evt:app-connect".into(),
            txid: None,
            kind: "event".into(),
            direction: "in".into(),
            satoshis: 0,
            status: "completed".into(),
            title: "Connected to HandCash Market".into(),
            counterparty: None,
            app_origin: Some("https://brc-cloud.handcash.io".into()),
            sort_ts_ms: now - 172_800_000,
        },
        ActivityRow {
            activity_id: "tx:failed".into(),
            txid: Some("66".repeat(32)),
            kind: "send".into(),
            direction: "out".into(),
            satoshis: -90_000,
            status: "failed".into(),
            title: "Failed send".into(),
            counterparty: None,
            app_origin: None,
            sort_ts_ms: now - 300_000_000,
        },
        ActivityRow {
            activity_id: "tx:dev-send".into(),
            txid: Some("77".repeat(32)),
            kind: "send".into(),
            direction: "out".into(),
            satoshis: -12_500,
            status: "confirmed".into(),
            title: "Send to Dev Wallet 1".into(),
            counterparty: None,
            app_origin: None,
            sort_ts_ms: now - 350_000_000,
        },
    ];
    for i in 0..18u64 {
        rows.push(ActivityRow {
            activity_id: format!("tx:extra-{i}"),
            txid: Some(format!("{:064x}", i + 100)),
            kind: if i % 2 == 0 { "receive".into() } else { "send".into() },
            direction: if i % 2 == 0 { "in".into() } else { "out".into() },
            satoshis: if i % 2 == 0 { 100_000 + (i as i64) * 1000 } else { -(50_000 + (i as i64) * 500) },
            status: "confirmed".into(),
            title: format!("Payment #{i}"),
            counterparty: Some(format!("$peer{i}")),
            app_origin: None,
            sort_ts_ms: now - (((i + 10) as i64) * 86_400_000),
        });
    }
    let mut meta = HashMap::new();
    meta.insert(
        "tx:bsv-in".into(),
        ActivityDisplayMeta {
            sender_name: Some("Alice".into()),
            sender_avatar: Some(TINY_PNG_DATA_URI.into()),
            ..Default::default()
        },
    );
    meta.insert(
        "tx:nft-batch".into(),
        ActivityDisplayMeta {
            method: Some("receive-collectable".into()),
            is_item: true,
            item_name: Some("Pixel Fox #1".into()),
            item_app: Some("Pixel Foxes".into()),
            item_image: Some(TINY_PNG_DATA_URI.into()),
            stack_images: vec![TINY_PNG_DATA_URI.into(), TINY_PNG_DATA_URI.into()],
            item_proven: true,
            batch_count: 2,
            ..Default::default()
        },
    );
    meta.insert(
        "tx:nft-art".into(),
        ActivityDisplayMeta {
            method: Some("receive-collectable".into()),
            is_item: true,
            item_name: Some("Pixel Fox #7".into()),
            item_app: Some("Pixel Foxes".into()),
            item_image: Some("https://example.invalid/loading.png".into()),
            item_proven: true,
            ..Default::default()
        },
    );
    meta.insert(
        "tx:token-mint".into(),
        ActivityDisplayMeta {
            method: Some("mint-token".into()),
            is_item: true,
            is_token: true,
            token_symbol: Some("REF".into()),
            token_amount_display: Some("1,000 REF".into()),
            ..Default::default()
        },
    );
    meta.insert(
        "tx:dev-send".into(),
        ActivityDisplayMeta {
            dev_wallet_label: Some("Dev Wallet 1".into()),
            ..Default::default()
        },
    );
    let mut snap = WalletSnapshot::default();
    snap.activity_total = rows.len() as u64;
    snap.activity = Arc::new(rows);
    snap.activity_meta = Arc::new(meta);
    snap.own_profile = Some(AccountProfileView {
        identity_key: format!("02{:064x}", 1),
        name: "Alice".into(),
        description: String::new(),
        image_data_url: Some(TINY_PNG_DATA_URI.into()),
    });
    snap
}

#[component]
fn ActivityLayoutHarness(width: u32, height: u32, start_empty: bool) -> Element {
    let profile = use_signal(sample_profile);
    let app_machine = use_aeon_machine::<AppMachine>();
    let mut snapshot = use_signal(|| if start_empty { WalletSnapshot::default() } else { populated_activity_snapshot() });
    let nav_section = use_signal(|| NavSection::Activity);
    let nav_child = use_signal(|| Option::<NavChild>::None);
    let currency = use_signal(|| DisplayCurrency::Usd);
    let fiat_code = use_signal(|| FiatCode::Usd);
    let fx_rates = use_signal(|| FxRates {
        usd_per_bsv: 50.0,
        ..Default::default()
    });
    let accepted_coins = use_signal(|| AcceptedCoins::Bitcoin);
    let appearance = use_signal(|| AppearancePreference::Dark);
    let toast = use_signal(|| Option::<ToastNotice>::None);
    let fresh_mnemonic = use_signal(|| Option::<String>::None);
    let css = &*SCOPED_SHEETS;
    let theme = build_theme_override_css(&ResolvedTheme::dark_handcash());
    let shell_style = format!("width: {width}px; height: {height}px; display: flex; flex-direction: column;");

    rsx! {
        HandCashThemeProvider {
            mode: ResolvedTheme::dark_handcash().mode,
            style { "{css}" }
            style { "{theme}" }
            div {
                class: ROOT_CLASSES,
                "data-hc": "",
                "data-aeon-mode": "dark",
                "data-aeon-platform": PLATFORM,
                div {
                    class: "app-shell",
                    style: "{shell_style}",
                    if start_empty {
                        button {
                            id: "populate-activity",
                            style: "height: 20px; width: 100px;",
                            onclick: move |_| snapshot.set(populated_activity_snapshot()),
                            "Populate"
                        }
                    }
                    Dashboard {
                        profile: profile.read().clone(),
                        app_machine,
                        snapshot,
                        nav_section,
                        nav_child,
                        currency,
                        fiat_code,
                        fx_rates,
                        accepted_coins,
                        appearance,
                        toast,
                        fresh_mnemonic,
                    }
                }
            }
        }
    }
}

fn has_cls(n: &aeon_native::NodeData, cls: &str) -> bool {
    n.attr("class").is_some_and(|c| c.split_whitespace().any(|t| t == cls))
}

fn find_desc_class(session: &AeonNativeSession, root: NodeId, cls: &str) -> Option<NodeId> {
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        let Some(n) = session.tree.get(id) else { continue; };
        if has_cls(n, cls) {
            return Some(id);
        }
        for &c in n.children.iter().rev() {
            stack.push(c);
        }
    }
    None
}

fn is_inside_text_overflow_viewport(session: &AeonNativeSession, mut id: NodeId) -> bool {
    while let Some(parent) = session.tree.get(id).and_then(|n| n.parent) {
        if let Some(pn) = session.tree.get(parent) {
            if pn.attr("data-aeon-part") == Some("viewport")
                || pn.attr("data-aeon-scope") == Some("text-overflow")
            {
                return true;
            }
        }
        id = parent;
    }
    false
}

fn assert_list_aligned(label: &str, session: &AeonNativeSession, min_lists: usize) {
    let lists: Vec<NodeId> = session
        .tree
        .nodes
        .iter()
        .flatten()
        .filter(|n| has_cls(n, "history-list"))
        .map(|n| n.id)
        .collect();
    let mut visible_lists = 0usize;
    for &list_id in &lists {
        let Some(lr) = session.layout.get(list_id).map(|l| l.abs_rect) else { continue; };
        if lr.width <= 0.0 || lr.height <= 0.0 { continue; }
        visible_lists += 1;
        let parent_cls = session.tree.get(list_id)
            .and_then(|n| n.parent)
            .and_then(|p| session.tree.get(p))
            .and_then(|p| p.attr("class"))
            .unwrap_or("");
        let is_side = parent_cls.contains("history-panel");
        let Some(list_node) = session.tree.get(list_id) else { continue; };
        let mut prev_bottom: Option<f32> = None;
        let mut icon_xs = Vec::new();
        let mut body_xs = Vec::new();
        let mut amt_rights = Vec::new();
        for (r_idx, &item_id) in list_node.children.iter().enumerate() {
            let Some(li_node) = session.tree.get(item_id) else { continue; };
            if li_node.tag() != Some("li") { continue; }
            let Some(ir) = session.layout.get(item_id).map(|l| l.abs_rect) else { continue; };
            let Some(btn_id) = find_desc_class(session, item_id, "history-row") else { continue; };
            let br = session.layout.get(btn_id).unwrap().abs_rect;
            let icon_r = find_desc_class(session, btn_id, "history-icon-wrap")
                .and_then(|id| session.layout.get(id))
                .map(|l| l.abs_rect)
                .expect("history-icon-wrap");
            let body_r = find_desc_class(session, btn_id, "history-body")
                .and_then(|id| session.layout.get(id))
                .map(|l| l.abs_rect)
                .expect("history-body");
            let amt_r = find_desc_class(session, btn_id, "history-amount-block")
                .and_then(|id| session.layout.get(id))
                .map(|l| l.abs_rect)
                .expect("history-amount-block");
            let title_r = find_desc_class(session, btn_id, "history-title")
                .and_then(|id| session.layout.get(id))
                .map(|l| l.abs_rect)
                .expect("history-title");
            icon_xs.push(icon_r.x);
            body_xs.push(body_r.x);
            amt_rights.push(amt_r.x + amt_r.width);

            if let Some(pb) = prev_bottom {
                assert!(ir.y >= pb - 0.5, "{label} ({parent_cls}) row {r_idx} overlaps previous: y={} < prev_bottom={}", ir.y, pb);
            }
            prev_bottom = Some(ir.y + ir.height);
            assert!((br.width - lr.width).abs() <= 1.5, "{label} ({parent_cls}) row {r_idx} width mismatch: {} vs list {}", br.width, lr.width);
            assert!((ir.height - br.height).abs() <= 0.5, "{label} ({parent_cls}) row {r_idx} li height {} != btn height {}", ir.height, br.height);
            assert!((icon_r.width - 36.0).abs() <= 0.5 && (icon_r.height - 36.0).abs() <= 0.5, "{label} row {r_idx} icon size drifted: {icon_r:?}");
            assert!(find_desc_class(session, btn_id, "history-title-row").is_none(), "{label} ({parent_cls}) row {r_idx} must not render history-title-row");
            assert!(find_desc_class(session, btn_id, "dev-wallet-badge--inline").is_none(), "{label} ({parent_cls}) row {r_idx} must not render dev-wallet-badge--inline");
            let min_title_h = if is_side { 17.5 } else { 18.5 };
            assert!(title_r.height >= min_title_h, "{label} ({parent_cls}) row {r_idx} title vertically crushed: {:.1} < {min_title_h}", title_r.height);
            assert!(title_r.width >= 30.0, "{label} ({parent_cls}) row {r_idx} title collapsed horizontally: {:.1}px < 30.0", title_r.width);
            assert!(body_r.width >= 50.0, "{label} ({parent_cls}) row {r_idx} history-body collapsed to {:.1}px (row={:.1}, icon={:.1}, amt={:.1})", body_r.width, br.width, icon_r.width, amt_r.width);
            assert!(amt_r.x + amt_r.width >= br.x + br.width - 16.0, "{label} ({parent_cls}) row {r_idx} amount drifted left: amt_right={:.1} vs row_right={:.1}", amt_r.x + amt_r.width, br.x + br.width);
            let btn_cy = br.y + br.height * 0.5;
            let body_cy = body_r.y + body_r.height * 0.5;
            let amt_cy = amt_r.y + amt_r.height * 0.5;
            assert!((body_cy - btn_cy).abs() <= 3.0, "{label} ({parent_cls}) row {r_idx} history-body not vertically centered: body_cy={body_cy:.1} vs btn_cy={btn_cy:.1} (body={body_r:?}, btn={br:?})");
            assert!((amt_cy - btn_cy).abs() <= 3.0, "{label} ({parent_cls}) row {r_idx} history-amount-block not vertically centered: amt_cy={amt_cy:.1} vs btn_cy={btn_cy:.1} (amt={amt_r:?}, btn={br:?})");
            if !is_side {
                assert!(ir.height >= 53.5, "{label} ({parent_cls}) row {r_idx} vertically crushed to {:.1}px", ir.height);
            }
            for (cname, cid) in [
                ("body", find_desc_class(session, btn_id, "history-body").unwrap()),
                ("amt", find_desc_class(session, btn_id, "history-amount-block").unwrap()),
            ] {
                let cr = session.layout.get(cid).unwrap().abs_rect;
                let mut st = vec![cid];
                while let Some(nid) = st.pop() {
                    if let Some(nd) = session.tree.get(nid) {
                        if nid != cid {
                            if let Some(nl) = session.layout.get(nid) {
                                let nr = nl.abs_rect;
                                if nr.width > 0.0 && nr.height > 0.0 {
                                    assert!(
                                        nr.y >= cr.y - 1.0 && nr.y + nr.height <= cr.y + cr.height + 1.0,
                                        "{label} ({parent_cls}) row {r_idx} {cname} vertical clip: {:?} ({:?}) y={:.1}..{:.1} vs container {:.1}..{:.1}",
                                        nd.tag(), nd.attr("class"), nr.y, nr.y + nr.height, cr.y, cr.y + cr.height
                                    );
                                    if !is_inside_text_overflow_viewport(session, nid) {
                                        assert!(
                                            nr.x >= cr.x - 1.0 && nr.x + nr.width <= cr.x + cr.width + 1.0,
                                            "{label} ({parent_cls}) row {r_idx} {cname} horizontal clip: {:?} ({:?}) x={:.1}..{:.1} vs container {:.1}..{:.1}",
                                            nd.tag(), nd.attr("class"), nr.x, nr.x + nr.width, cr.x, cr.x + cr.width
                                        );
                                    }
                                }
                            }
                        }
                        for &ch in &nd.children { st.push(ch); }
                    }
                }
            }
        }
        assert!(!icon_xs.is_empty(), "{label} ({parent_cls}) had no activity rows");
        let spread = |xs: &[f32]| -> f32 {
            xs.iter().copied().fold(f32::NEG_INFINITY, f32::max)
                - xs.iter().copied().fold(f32::INFINITY, f32::min)
        };
        assert!(spread(&icon_xs) <= 0.5, "{label} ({parent_cls}) icon_x skewed: {icon_xs:?}");
        assert!(spread(&body_xs) <= 0.5, "{label} ({parent_cls}) body_x skewed: {body_xs:?}");
        assert!(spread(&amt_rights) <= 0.5, "{label} ({parent_cls}) amt_right skewed: {amt_rights:?}");
    }
    assert!(visible_lists >= min_lists, "{label}: expected at least {min_lists} visible history lists, got {visible_lists}");
}

#[test]
fn inspect_activity_job_and_swap_rows_layout() {
    use handcash_app::ui::activity::{
        PendingPhraseImportRow, SigninApprovalRowItem, SigninApprovalView, SwapActivityRow,
        SwapActivityView, WalletJobRow, WalletJobView,
    };

    #[component]
    fn MixedRowsHarness() -> Element {
        let css = &*SCOPED_SHEETS;
        let theme = build_theme_override_css(&ResolvedTheme::dark_handcash());
        rsx! {
            HandCashThemeProvider {
                mode: ResolvedTheme::dark_handcash().mode,
                style { "{css}" }
                style { "{theme}" }
                div {
                    class: ROOT_CLASSES,
                    "data-hc": "",
                    "data-aeon-mode": "dark",
                    "data-aeon-platform": PLATFORM,
                    div {
                        class: "history-embedded history-with-filters",
                        style: "width: 752px; height: 220px; display: flex; flex-direction: column;",
                        ul { class: "history-list",
                            WalletJobRow {
                                job: WalletJobView {
                                    id: "job-1".into(),
                                    kind: "balance-heal".into(),
                                    face: "running".into(),
                                    title: "Refreshing wallet balance and checking unspent outputs".into(),
                                    count: Some("42%".into()),
                                    detail: Some("Scanning 1,240 outputs across baskets".into()),
                                    progress_value: Some(42),
                                    progress_max: Some(100),
                                },
                            }
                            PendingPhraseImportRow {
                                source_address: "1Addr".to_string(),
                                moved: 12,
                                offset: 50,
                                failed: 1,
                                skipped: 2,
                                stopped_for_funds: false,
                            }
                            SigninApprovalRowItem {
                                row: SigninApprovalView {
                                    key: "sr-1".into(),
                                    face: "pending".into(),
                                    title: "Sign-in request from MacBook Pro".into(),
                                    detail: "Waiting for approval".into(),
                                    label: "MacBook Pro".into(),
                                    location: "New York, US".into(),
                                    via_local: false,
                                    requested_at: "2m ago".into(),
                                    expires_at: "5m".into(),
                                    pairing_length: None,
                                    pairing_attempts: 0,
                                    live: true,
                                    code: None,
                                },
                            }
                            SwapActivityRow {
                                row_key: "swap-1".to_string(),
                                swap: SwapActivityView {
                                    id: "swap-1".into(),
                                    from_coin: "bsv".into(),
                                    to_coin: "ltc".into(),
                                    title: "Swap BSV to LTC".into(),
                                    route_label: "BSV -> LTC".into(),
                                    status: "Confirming deposit".into(),
                                    tone: "moving".into(),
                                    state: "locking".into(),
                                    amount: "0.25 LTC".into(),
                                    when: Some("1m ago".into()),
                                },
                            }
                            for i in 0..8u32 {
                                SwapActivityRow {
                                    key: "swap-extra-{i}",
                                    row_key: format!("swap-extra-{i}"),
                                    swap: SwapActivityView {
                                        id: format!("swap-extra-{i}"),
                                        from_coin: "bsv".into(),
                                        to_coin: "btc".into(),
                                        title: format!("Completed swap #{i} with a long title that should never push or skew columns"),
                                        route_label: "BSV -> BTC".into(),
                                        status: "Settled".into(),
                                        tone: "done".into(),
                                        state: "done".into(),
                                        amount: "0.0042 BTC".into(),
                                        when: Some("3 days ago".into()),
                                    },
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    handcash_app::theme::register_bundled_fonts();
    let dom = VirtualDom::new(MixedRowsHarness);
    let session = AeonNativeSession::from_virtual_dom(dom, 800.0, 400.0);
    assert_list_aligned("MIXED JOB/SIGNIN/SWAP OVERFLOWING LIST", &session, 1);
    // WalletJobRow carries title + progress bar + detail and must not be squished to 52px
    let job_li = session
        .tree
        .nodes
        .iter()
        .flatten()
        .find(|n| n.attr("data-aeon-scope") == Some("wallet-job"))
        .map(|n| n.id)
        .expect("wallet-job li");
    let job_h = session.layout.get(job_li).unwrap().abs_rect.height;
    assert!(job_h >= 58.0, "WalletJobRow vertically crushed to {job_h}px");
}

#[test]
fn inspect_activity_list_layout_wide_and_compact() {
    handcash_app::theme::register_bundled_fonts();
    let dir = std::env::temp_dir().join(format!("hc-activity-layout-{}", std::process::id()));
    let svc = handcash_app::state::AppServices::open_in(dir.clone(), false).unwrap();
    for (label, w, h, expected_lists) in [("WIDE 1120x820", 1120u32, 820u32, 2), ("MED 984x652", 984u32, 652u32, 2), ("COMPACT 420x820", 420u32, 820u32, 1)] {
        let dom = VirtualDom::new_with_props(
            ActivityLayoutHarness,
            ActivityLayoutHarnessProps { width: w, height: h, start_empty: false },
        );
        dom.provide_root_context(Arc::clone(&svc));
        let session = AeonNativeSession::from_virtual_dom(dom, w as f32, h as f32);
        assert_list_aligned(label, &session, expected_lists);
    }
    // Also test dynamic empty -> populated transition (real app boot path)
    let dom = VirtualDom::new_with_props(
        ActivityLayoutHarness,
        ActivityLayoutHarnessProps { width: 1120, height: 820, start_empty: true },
    );
    dom.provide_root_context(Arc::clone(&svc));
    let mut session = AeonNativeSession::from_virtual_dom(dom, 1120.0, 820.0);
    if let Some(btn) = session.tree.nodes.iter().flatten().find(|n| n.attr("id") == Some("populate-activity")).map(|n| n.id) {
        let r = session.layout.get(btn).unwrap().abs_rect;
        session.dispatch_pointer_down(r.x + 5.0, r.y + 5.0, dioxus::html::input_data::MouseButton::Primary);
        session.dispatch_pointer_up(r.x + 5.0, r.y + 5.0, dioxus::html::input_data::MouseButton::Primary);
        session.sync();
        session.relayout();
    }
    assert_list_aligned("WIDE DYNAMIC EMPTY->POPULATED", &session, 2);

    // Regression: switching away from Activity (display:none on .wallet-nav-slot) and back
    // must never collapse [data-aeon-scope="text-overflow"] or its viewport to 0px width.
    let click_visible_tab = |session: &mut AeonNativeSession, title: &str| {
        let id = session
            .tree
            .nodes
            .iter()
            .flatten()
            .find(|n| {
                n.tag() == Some("button")
                    && n.attr("role") == Some("tab")
                    && n.attr("title") == Some(title)
                    && session.layout.get(n.id).is_some_and(|l| l.abs_rect.width > 10.0)
            })
            .map(|n| n.id)
            .unwrap_or_else(|| panic!("visible tab '{title}' not found"));
        let r = session.layout.get(id).unwrap().abs_rect;
        session.dispatch_pointer_down(r.x + 5.0, r.y + 5.0, dioxus::html::input_data::MouseButton::Primary);
        session.dispatch_pointer_up(r.x + 5.0, r.y + 5.0, dioxus::html::input_data::MouseButton::Primary);
        session.sync();
        session.relayout();
    };
    click_visible_tab(&mut session, "Collect");
    click_visible_tab(&mut session, "Activity");
    assert_list_aligned("WIDE AFTER TAB SWITCH", &session, 2);

    // Assert every visible Activity row's TextOverflowCarousel and viewport keep full width.
    let mut checked_text_overflow = 0usize;
    for node in session.tree.nodes.iter().flatten() {
        if node.attr("data-aeon-scope") == Some("text-overflow")
            && node
                .attr("class")
                .is_some_and(|c| c.contains("history-title-text") || c.contains("history-when-text"))
        {
            let tr = session.layout.get(node.id).expect("text-overflow layout").abs_rect;
            assert!(
                tr.width >= 50.0 && tr.height >= 12.0,
                "Activity text-overflow collapsed after tab switch: {:?} rect={tr:?}",
                node.attr("class")
            );
            if let Some(&vp_id) = node.children.first() {
                let vr = session.layout.get(vp_id).expect("viewport layout").abs_rect;
                assert!(
                    vr.width >= 50.0 && vr.height >= 12.0,
                    "Activity text-overflow viewport collapsed after tab switch: rect={vr:?}"
                );
            }
            checked_text_overflow += 1;
        }
    }
    assert!(checked_text_overflow >= 6, "expected at least 6 Activity text-overflow nodes, got {checked_text_overflow}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn activity_row_button_images_never_overflow_icon_frame() {
    #[component]
    fn LargeImgActivityHarness() -> Element {
        let ov = build_theme_override_css(&ResolvedTheme::dark_handcash());
        let big_img = aeon_native::ImageAttr::new(
            aeon_native::ImagePixels::rgba8(256, 256, vec![0xff; 256 * 256 * 4]).unwrap(),
        )
        .into_attr_value();
        let scoped = SCOPED_SHEETS.as_str();
        rsx! {
            style { "{scoped}" }
            style { "{ov}" }
            div {
                class: "{ROOT_CLASSES}",
                "data-hc": "",
                "data-platform": PLATFORM,
                "data-aeon-theme": "handcash",
                "data-aeon-mode": "dark",
                style: "width: 420px; height: 420px; display: flex; flex-direction: column;",
                ul { class: "history-list",
                    li {
                        button {
                            r#type: "button",
                            class: "history-row history-row-btn",
                            div { class: "history-icon-wrap",
                                span { class: "history-icon-stack",
                                    span { class: "history-icon-stack-face",
                                        img { width: "28", height: "28", "aeon-image": big_img.clone() }
                                    }
                                }
                                div { class: "history-icon",
                                    img { class: "history-item-thumb", width: "34", height: "34", "aeon-image": big_img.clone() }
                                }
                                span { class: "history-app-badge",
                                    span { "data-aeon-part": "avatar",
                                        img { width: "12", height: "12", "aeon-image": big_img.clone() }
                                    }
                                }
                            }
                            div { class: "history-body",
                                strong { class: "history-title", "Pixel Fox #7" }
                                span { class: "history-when", "2 hours ago" }
                            }
                            div { class: "history-amount-block",
                                span { class: "history-amount", "1 item" }
                            }
                        }
                    }
                }
            }
        }
    }

    handcash_app::theme::register_bundled_fonts();
    let dom = VirtualDom::new(LargeImgActivityHarness);
    let session = AeonNativeSession::from_virtual_dom(dom, 420.0, 420.0);

    let mut img_count = 0usize;
    for node in session.tree.nodes.iter().flatten() {
        if node.tag() == Some("img") {
            let rect = session.layout.get(node.id).expect("img layout").abs_rect;
            assert!(
                rect.width <= 36.5 && rect.height <= 36.5,
                "Activity row button <img> overflowed 36px icon frame: class={:?} rect={rect:?}",
                node.attr("class")
            );
            img_count += 1;
        }
    }
    assert_eq!(img_count, 3, "expected 3 Activity row images (stack, thumb, app-badge)");

    let btn = session
        .tree
        .nodes
        .iter()
        .flatten()
        .find(|n| n.attr("class").is_some_and(|c| c.contains("history-row-btn")))
        .map(|n| n.id)
        .expect("history-row-btn");
    let btn_rect = session.layout.get(btn).unwrap().abs_rect;
    assert!(
        btn_rect.height <= 80.0,
        "Activity row button expanded vertically due to oversized image: rect={btn_rect:?}"
    );
}

#[test]
fn send_flow_and_avatar_images_never_overflow_frames() {
    #[component]
    fn SendAndAvatarImagesHarness() -> Element {
        let ov = build_theme_override_css(&ResolvedTheme::dark_handcash());
        let big_img = aeon_native::ImageAttr::new(
            aeon_native::ImagePixels::rgba8(256, 256, vec![0xff; 256 * 256 * 4]).unwrap(),
        )
        .into_attr_value();
        let scoped = SCOPED_SHEETS.as_str();
        rsx! {
            style { "{scoped}" }
            style { "{ov}" }
            div {
                class: "{ROOT_CLASSES}",
                "data-hc": "",
                "data-platform": PLATFORM,
                "data-aeon-theme": "handcash",
                "data-aeon-mode": "dark",
                style: "width: 420px; height: 600px; display: flex; flex-direction: column; gap: 12px;",
                // SendBntPanel preview: direct ArtworkImage inside .fungible-avatar
                div { class: "send-collectable-preview",
                    span { class: "fungible-avatar", style: "--fungible-face: 48px; --art-radius: 6px;",
                        img { class: "fungible-avatar-image", width: "48", height: "48", "aeon-image": big_img.clone() }
                    }
                    span { class: "fungible-avatar", style: "--fungible-face: 48px; --art-radius: 6px;",
                        span { class: "deferred-image",
                            img { class: "fungible-avatar-image", width: "48", height: "48", "aeon-image": big_img.clone() }
                        }
                    }
                }
                // SendCollectablePanel single & batch previews
                div { class: "send-collectable-preview",
                    div { class: "collectable-media collectable-media-sm",
                        img { class: "collectable-img", width: "48", height: "48", "aeon-image": big_img.clone() }
                    }
                    span { class: "burn-hero-media burn-hero-media--batch",
                        span { class: "burn-batch-preview",
                            span { class: "deferred-image",
                                img { width: "40", height: "40", "aeon-image": big_img.clone() }
                            }
                        }
                    }
                    span { class: "burn-hero-media",
                        img { class: "burn-hero-image", width: "48", height: "48", "aeon-image": big_img.clone() }
                    }
                }
                // Profile & Peer avatars
                div { style: "display: flex; gap: 8px;",
                    span { class: "profile-avatar", style: "width: 32px; height: 32px;",
                        img { "aeon-image": big_img.clone() }
                    }
                    span { class: "friend-avatar", "data-aeon-part": "peer-avatar", style: "width: 32px; height: 32px;",
                        img { class: "peer-avatar-image", "aeon-image": big_img.clone() }
                    }
                }
            }
        }
    }

    handcash_app::theme::register_bundled_fonts();
    let dom = VirtualDom::new(SendAndAvatarImagesHarness);
    let session = AeonNativeSession::from_virtual_dom(dom, 420.0, 600.0);

    let mut img_count = 0usize;
    for node in session.tree.nodes.iter().flatten() {
        if node.tag() == Some("img") {
            let rect = session.layout.get(node.id).expect("img layout").abs_rect;
            assert!(
                rect.width <= 48.5 && rect.height <= 48.5,
                "Send/avatar <img> overflowed 48px frame: class={:?} rect={rect:?}",
                node.attr("class")
            );
            img_count += 1;
        }
    }
    assert_eq!(img_count, 7, "expected 7 bounded Send/Burn/Avatar images");
}

#[test]
fn theme_toggle_dark_light_dark_preserves_home_activity_layout() {
    use aeon_ui::{app_shell, aeon_primitives::AsideState};
    #[component]
    fn ThemeToggleHarness() -> Element {
        let profile = use_signal(sample_profile);
        let app_machine = use_aeon_machine::<AppMachine>();
        let mut snapshot = use_signal(|| {
            let mut s = populated_activity_snapshot();
            let mut rows = (*s.activity).clone();
            let now = handcash_app::state::now_ms();
            rows.insert(0, ActivityRow {
                activity_id: "tx:raw-0".into(),
                txid: Some("aa".repeat(32)),
                kind: "tx".into(),
                direction: "in".into(),
                satoshis: 0,
                status: "mined".into(),
                title: "tx".into(),
                counterparty: None,
                app_origin: None,
                sort_ts_ms: now - 10_000,
            });
            rows.insert(1, ActivityRow {
                activity_id: "tx:raw-1".into(),
                txid: Some("bb".repeat(32)),
                kind: "tx".into(),
                direction: "in".into(),
                satoshis: 0,
                status: "mined".into(),
                title: "tx".into(),
                counterparty: None,
                app_origin: None,
                sort_ts_ms: now - 20_000,
            });
            s.activity = Arc::new(rows);
            s
        });
        let nav_section = use_signal(|| NavSection::Activity);
        let nav_child = use_signal(|| Option::<NavChild>::None);
        let currency = use_signal(|| DisplayCurrency::Usd);
        let fiat_code = use_signal(|| FiatCode::Usd);
        let fx_rates = use_signal(|| FxRates {
            usd_per_bsv: 50.0,
            ..Default::default()
        });
        let accepted_coins = use_signal(|| AcceptedCoins::Bitcoin);
        let mut appearance = use_signal(|| AppearancePreference::System);
        let toast = use_signal(|| Option::<ToastNotice>::None);
        let fresh_mnemonic = use_signal(|| Option::<String>::None);
        let resolved = ResolvedTheme::dark_handcash().with_preference(*appearance.read());
        let theme_override_css = handcash_app::theme::cached_theme_override_css(&resolved);
        rsx! {
            HandCashThemeProvider {
                mode: resolved.mode,
                if !cfg!(feature = "desktop") {
                    link {
                        rel: "stylesheet",
                        href: "https://fonts.googleapis.com/css2?family=Archivo:wght@400;500;600;700&family=Syncopate:wght@700&display=swap",
                    }
                    style { "{SCOPED_SHEETS.as_str()}" }
                }
                style { "{theme_override_css}" }
                div {
                    class: ROOT_CLASSES,
                    "data-hc": "",
                    "data-aeon-mode": resolved.mode.as_str(),
                    "data-aeon-platform": PLATFORM,
                    app_shell::Root {
                        aside: AsideState::Collapsed,
                        dock_visible: false,
                        observe_layout_mode: false,
                        class: "app-shell",
                        "data-app-state": "ready",
                        app_shell::Header { class: "titlebar aeon-titlebar",
                            handcash_app::ui::BrandLogo { size: 28, show_wordmark: true }
                            button {
                                id: "toggle-os-theme",
                                style: "width: 40px; height: 24px;",
                                onclick: move |_| {
                                    let next = match *appearance.read() {
                                        AppearancePreference::Light => AppearancePreference::Dark,
                                        _ => AppearancePreference::Light,
                                    };
                                    appearance.set(next);
                                },
                                "T"
                            }
                            button {
                                id: "bump-snap",
                                style: "width: 40px; height: 24px;",
                                onclick: move |_| {
                                    let mut next = snapshot.read().clone();
                                    next.balance.displayed_sats += 1;
                                    snapshot.set(next);
                                },
                                "S"
                            }
                        }
                        app_shell::Content { class: "stage",
                            Dashboard {
                                profile: profile.read().clone(),
                                app_machine,
                                snapshot,
                                nav_section,
                                nav_child,
                                currency,
                                fiat_code,
                                fx_rates,
                                accepted_coins,
                                appearance,
                                toast,
                                fresh_mnemonic,
                            }
                        }
                    }
                }
            }
        }
    }

    handcash_app::theme::register_bundled_fonts();
    let dir = std::env::temp_dir().join(format!("hc-theme-toggle-{}", std::process::id()));
    let svc = handcash_app::state::AppServices::open_in(dir.clone(), false).unwrap();
    let dom = VirtualDom::new(ThemeToggleHarness);
    dom.provide_root_context(Arc::clone(&svc));
    let mut session = AeonNativeSession::from_virtual_dom(dom, 984.0, 652.0);
    session.set_scale_factor(1.25);
    let _ = session.paint_scene();

    assert_list_aligned("INITIAL DARK", &session, 2);

    let click_btn = |session: &mut AeonNativeSession, pred: &dyn Fn(&aeon_native::NodeData) -> bool, label: &str| {
        let id = session
            .tree
            .nodes
            .iter()
            .flatten()
            .find(|n| pred(n) && session.layout.get(n.id).is_some_and(|l| l.abs_rect.width > 5.0 && l.abs_rect.height > 5.0))
            .map(|n| n.id)
            .unwrap_or_else(|| panic!("button '{label}' not found"));
        let r = session.layout.get(id).unwrap().abs_rect;
        session.dispatch_pointer_move(r.x + 5.0, r.y + 5.0);
        session.dispatch_pointer_down(r.x + 5.0, r.y + 5.0, dioxus::html::input_data::MouseButton::Primary);
        session.dispatch_pointer_up(r.x + 5.0, r.y + 5.0, dioxus::html::input_data::MouseButton::Primary);
        session.sync();
        let _ = session.paint_scene();
    };

    // Sequence -1: Toggle Dark -> Light -> Dark directly WHILE Activity is visible (Omarchy OS theme switch!)
    click_btn(&mut session, &|n| n.attr("id") == Some("toggle-os-theme"), "os light");
    assert_list_aligned("ON-ACTIVITY LIGHT", &session, 2);
    click_btn(&mut session, &|n| n.attr("id") == Some("toggle-os-theme"), "os dark");
    assert_list_aligned("ON-ACTIVITY DARK2", &session, 2);
    click_btn(&mut session, &|n| n.attr("id") == Some("bump-snap"), "bump snap");
    assert_list_aligned("ON-ACTIVITY DARK2 AFTER SNAP", &session, 2);

    let click_radio = |session: &mut AeonNativeSession, title: &str| {
        let id = session
            .tree
            .nodes
            .iter()
            .flatten()
            .find(|n| n.attr("role") == Some("radio") && n.attr("title") == Some(title))
            .map(|n| n.id)
            .unwrap_or_else(|| panic!("radio '{title}' not found"));
        if let Some(scroll_id) = session.tree.find_scroll_ancestor(id) {
            let sr = session.layout.get(scroll_id).unwrap().abs_rect;
            let rr = session.layout.get(id).unwrap().abs_rect;
            if rr.y + rr.height > sr.y + sr.height {
                let delta = (rr.y + rr.height) - (sr.y + sr.height) + 20.0;
                session.tree.get_mut(scroll_id).unwrap().scroll.scroll_y += delta;
                session.relayout();
                let _ = session.paint_scene();
            }
        }
        let r = session.layout.get(id).unwrap().abs_rect;
        session.dispatch_pointer_down(r.x + 5.0, r.y + 5.0, dioxus::html::input_data::MouseButton::Primary);
        session.dispatch_pointer_up(r.x + 5.0, r.y + 5.0, dioxus::html::input_data::MouseButton::Primary);
        session.sync();
        let _ = session.paint_scene();
    };

    // Sequence 0: Dark (Activity) -> Settings -> Light -> Dark -> Activity (WITHOUT visiting Activity in Light mode!)
    click_btn(&mut session, &|n| n.tag() == Some("button") && n.attr("role") == Some("tab") && n.attr("title") == Some("Settings"), "Settings tab 0");
    click_radio(&mut session, "Light");
    click_radio(&mut session, "Dark");
    click_btn(&mut session, &|n| n.tag() == Some("button") && n.attr("role") == Some("tab") && n.attr("title") == Some("Activity"), "Activity tab 0");
    assert_list_aligned("AFTER DARK->SETTINGS->LIGHT->DARK->ACTIVITY", &session, 2);

    // Sequence 1: Dark -> Settings -> Light -> Activity -> Settings -> Dark -> Activity
    click_btn(&mut session, &|n| n.tag() == Some("button") && n.attr("role") == Some("tab") && n.attr("title") == Some("Settings"), "Settings tab");
    click_radio(&mut session, "Light");
    let style_texts_light: Vec<usize> = session.tree.nodes.iter().flatten().filter(|n| n.tag() == Some("style")).map(|n| n.children.iter().filter_map(|c| session.tree.get(*c).and_then(|t| t.text()).map(|s| s.len())).sum()).collect();
    eprintln!("LIGHT style lengths: {style_texts_light:?}");
    click_btn(&mut session, &|n| n.tag() == Some("button") && n.attr("role") == Some("tab") && n.attr("title") == Some("Activity"), "Activity tab (light)");
    assert_list_aligned("LIGHT ACTIVITY", &session, 2);
    if let Ok(png) = session.render_to_png() {
        let _ = std::fs::write("/tmp/hc-light.png", png);
    }

    click_btn(&mut session, &|n| n.tag() == Some("button") && n.attr("role") == Some("tab") && n.attr("title") == Some("Settings"), "Settings tab (2)");
    click_radio(&mut session, "Dark");
    let style_texts_dark: Vec<usize> = session.tree.nodes.iter().flatten().filter(|n| n.tag() == Some("style")).map(|n| n.children.iter().filter_map(|c| session.tree.get(*c).and_then(|t| t.text()).map(|s| s.len())).sum()).collect();
    eprintln!("DARK2 style lengths: {style_texts_dark:?}");
    click_btn(&mut session, &|n| n.tag() == Some("button") && n.attr("role") == Some("tab") && n.attr("title") == Some("Activity"), "Activity tab (dark2)");

    for node in session.tree.nodes.iter().flatten() {
        if node.tag() == Some("img") && has_cls(node, "history-asset-logo") {
            if let Some(l) = session.layout.get(node.id) {
                assert!(l.abs_rect.width <= 36.5 && l.abs_rect.height <= 36.5, "history-asset-logo unconstrained after theme toggle: {:?}", l.abs_rect);
            }
        }
    }
    assert_list_aligned("AFTER DARK->LIGHT->ACTIVITY->DARK->ACTIVITY", &session, 2);
    // Sequence 2: Direct toggle Light -> Dark while Activity is visible (Omarchy / System path)
    click_btn(&mut session, &|n| n.tag() == Some("button") && n.attr("role") == Some("tab") && n.attr("title") == Some("Settings"), "Settings tab (3)");
    click_radio(&mut session, "System");
    click_radio(&mut session, "Light");
    click_radio(&mut session, "System");
    click_btn(&mut session, &|n| n.tag() == Some("button") && n.attr("role") == Some("tab") && n.attr("title") == Some("Activity"), "Activity tab (3)");
    assert_list_aligned("AFTER SYSTEM->LIGHT->SYSTEM->ACTIVITY", &session, 2);
    if let Ok(png) = session.render_to_png() {
        let _ = std::fs::write("/tmp/hc-dark-after.png", png);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn real_handcash_app_theme_toggle_dark_light_dark_keeps_activity_intact() {
    tokio::task::block_in_place(|| {
        handcash_app::theme::register_bundled_fonts();
        let dir = std::env::temp_dir().join(format!("hc-real-theme-toggle-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let svc = handcash_app::state::AppServices::open_in(dir.clone(), false).unwrap();
        let (summary, _phrase) = svc.create_vault("clown", "StrongPass1234!", "main").unwrap();
        let _ = svc.create_vault_account();
        let _ = svc.switch_vault_account(0);
        svc.save_appearance(AppearancePreference::Dark);
        // Seed real SQLite activity rows: 3 zero-sat 'tx' rows (like BRC-38) + 3 BSV rows
        {
            use sha2::{Digest, Sha256};
            let mut h = Sha256::new();
            h.update(summary.account_id.trim().as_bytes());
            let hex_id = hex::encode(h.finalize());
            let db_path = dir.join("engine-accounts").join(&hex_id[..24]).join("wallet.sqlite3");
            let store = handcash_storage::AccountStore::open(db_path, 1).unwrap();
            let now = handcash_app::state::now_ms();
            for i in 0..3u64 {
                let txid = format!("{:064x}", i + 10);
                let _ = store.record_received_activity_if_missing(&txid, 0, "", None, true, now - (i as i64) * 10_000);
            }
            for i in 0..10u64 {
                let txid = format!("{:064x}", i + 20);
                let _ = store.record_received_activity_if_missing(&txid, 50_000 + i * 1000, "Received BSV", Some("$alice"), true, now - ((i + 5) as i64) * 10_000);
            }
        }
        let (boot_tx, boot_rx) = tokio::sync::watch::channel(handcash_app::StartupPhase::Loading {
            label: "Starting HandCash…",
            step: 0,
            total: 3,
        });
        let dom = VirtualDom::new(handcash_app::HandCashBootstrapApp);
        dom.provide_root_context(handcash_app::StartupHandle { rx: boot_rx });
        let mut session = AeonNativeSession::from_virtual_dom(dom, 984.0, 652.0);
        session.set_scale_factor(1.25);
        let _ = session.paint_scene();
        let _ = boot_tx.send(handcash_app::StartupPhase::Ready(Arc::clone(&svc)));
        // Drive bootstrap async transition
        for _ in 0..10 {
            session.sync();
            let _ = session.paint_scene();
            if session.tree.nodes.iter().flatten().any(|n| has_cls(n, "history-list")) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_list_aligned("REAL BOOTSTRAP INITIAL DARK", &session, 2);

        let click_node = |session: &mut AeonNativeSession, id: NodeId| {
            let r = session.layout.get(id).unwrap().abs_rect;
            session.dispatch_pointer_move(r.x + r.width * 0.5, r.y + r.height * 0.5);
            let _ = session.paint_scene();
            session.dispatch_pointer_down(r.x + r.width * 0.5, r.y + r.height * 0.5, dioxus::html::input_data::MouseButton::Primary);
            let _ = session.paint_scene();
            session.dispatch_pointer_up(r.x + r.width * 0.5, r.y + r.height * 0.5, dioxus::html::input_data::MouseButton::Primary);
            let _ = session.paint_scene();
        };
        let find_tab = |session: &AeonNativeSession, title: &str| {
            session.tree.nodes.iter().flatten().find(|n| {
                n.tag() == Some("button") && n.attr("role") == Some("tab") && n.attr("title") == Some(title)
                    && session.layout.get(n.id).is_some_and(|l| l.abs_rect.width > 5.0)
            }).map(|n| n.id).unwrap_or_else(|| panic!("tab {title} not found"))
        };
        let find_radio = |session: &mut AeonNativeSession, title: &str| {
            let id = session.tree.nodes.iter().flatten().find(|n| {
                n.attr("role") == Some("radio") && n.attr("title") == Some(title)
            }).map(|n| n.id).unwrap_or_else(|| panic!("radio {title} not found"));
            if let Some(scroll_id) = session.tree.find_scroll_ancestor(id) {
                let sr = session.layout.get(scroll_id).unwrap().abs_rect;
                let rr = session.layout.get(id).unwrap().abs_rect;
                if rr.y + rr.height > sr.y + sr.height {
                    let delta = (rr.y + rr.height) - (sr.y + sr.height) + 20.0;
                    session.tree.get_mut(scroll_id).unwrap().scroll.scroll_y += delta;
                    session.relayout();
                    let _ = session.paint_scene();
                }
            }
            id
        };

        // Scroll Activity list down and hover first row before switching
        if let Some(row_btn) = session.tree.nodes.iter().flatten().find(|n| has_cls(n, "history-row-btn")).map(|n| n.id) {
            if let Some(rr) = session.layout.get(row_btn).map(|l| l.abs_rect) {
                session.dispatch_pointer_move(rr.x + 20.0, rr.y + 10.0);
                session.dispatch_wheel(rr.x + 20.0, rr.y + 10.0, 0.0, -120.0);
                let _ = session.paint_scene();
            }
        }

        let settings = find_tab(&session, "Settings");
        click_node(&mut session, settings);
        let light = find_radio(&mut session, "Light");
        click_node(&mut session, light);
        let dark = find_radio(&mut session, "Dark");
        click_node(&mut session, dark);
        let act = find_tab(&session, "Activity");
        click_node(&mut session, act);

        // Open PaymentDetails -> Back -> Settings -> Light -> Dark -> Activity
        if let Some(row_btn) = session.tree.nodes.iter().flatten().find(|n| {
            has_cls(n, "history-row-btn") && session.layout.get(n.id).is_some_and(|l| l.abs_rect.x < 500.0 && l.abs_rect.width > 10.0)
        }).map(|n| n.id) {
            click_node(&mut session, row_btn);
            if let Some(back_btn) = session.tree.nodes.iter().flatten().find(|n| {
                n.tag() == Some("button") && n.attr("title") == Some("Back") && session.layout.get(n.id).is_some_and(|l| l.abs_rect.width > 5.0)
            }).map(|n| n.id) {
                click_node(&mut session, back_btn);
            }
        }
        let settings = find_tab(&session, "Settings");
        click_node(&mut session, settings);
        let light = find_radio(&mut session, "Light");
        click_node(&mut session, light);
        session.set_viewport(420.0, 652.0);
        session.sync();
        let _ = session.paint_scene();
        session.set_viewport(984.0, 652.0);
        session.sync();
        let _ = session.paint_scene();
        let dark = find_radio(&mut session, "Dark");
        click_node(&mut session, dark);
        let act = find_tab(&session, "Activity");
        click_node(&mut session, act);

        for node in session.tree.nodes.iter().flatten() {
            if node.tag() == Some("img") && has_cls(node, "history-asset-logo") {
                if let Some(l) = session.layout.get(node.id) {
                    assert!(l.abs_rect.width <= 36.5 && l.abs_rect.height <= 36.5, "REAL APP history-asset-logo unconstrained: {:?}", l.abs_rect);
                }
            }
        }
        assert_list_aligned("REAL APP AFTER DARK->LIGHT->DARK", &session, 2);
        if let Ok(png) = session.render_to_png() {
            let _ = std::fs::write("/tmp/hc-real-dark2.png", png);
        }
        let _ = std::fs::remove_dir_all(&dir);
    });
}

#[test]
fn activity_view_title_row_timestamps_fade_and_inactive_scrollbar() {
    handcash_app::theme::register_bundled_fonts();
    let dir = std::env::temp_dir().join(format!("hc-activity-fade-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let svc = handcash_app::state::AppServices::open_in(dir.clone(), false).unwrap();
    let dom = VirtualDom::new_with_props(
        ActivityLayoutHarness,
        ActivityLayoutHarnessProps {
            width: 1120,
            height: 760,
            start_empty: false,
        },
    );
    dom.provide_root_context(Arc::clone(&svc));
    let mut session = AeonNativeSession::from_virtual_dom(dom, 1120.0, 760.0);

    // 1. Both main Activity feed and side Your activity card render bottom fade scrims
    // and hide scrollbars while inactive.
    let lists: Vec<NodeId> = session
        .tree
        .nodes
        .iter()
        .flatten()
        .filter(|n| has_cls(n, "history-list"))
        .map(|n| n.id)
        .collect();
    let mut checked_lists = 0usize;
    let mut checked_side_timestamps = 0usize;
    for list_id in lists {
        let Some(lr) = session.layout.get(list_id) else { continue; };
        if lr.abs_rect.width <= 0.0 || lr.abs_rect.height <= 0.0 {
            continue;
        }
        checked_lists += 1;
        assert!(
            lr.style.scrollbar_hidden,
            "history-list scrollbar should be hidden when inactive"
        );

        let parent_id = session.tree.get(list_id).and_then(|n| n.parent).unwrap();
        let parent_cls = session
            .tree
            .get(parent_id)
            .and_then(|p| p.attr("class"))
            .unwrap_or("");
        let fade_id = find_desc_class(&session, parent_id, "history-bottom-fade")
            .expect("history-bottom-fade scrim missing");
        let fade_rect = session.layout.get(fade_id).unwrap().abs_rect;
        assert!(
            fade_rect.width >= lr.abs_rect.width - 2.0 && fade_rect.height >= 24.0,
            "history-bottom-fade collapsed: {fade_rect:?} (list={:?})",
            lr.abs_rect
        );

        if parent_cls.contains("history-panel") {
            let list_node = session.tree.get(list_id).unwrap();
            for &li_id in &list_node.children {
                if let Some(btn_id) = find_desc_class(&session, li_id, "history-row") {
                    if let Some(amt_id) = find_desc_class(&session, btn_id, "history-amount-block") {
                        let mut st = vec![amt_id];
                        while let Some(nid) = st.pop() {
                            if let Some(nd) = session.tree.get(nid) {
                                if nd.attr("data-aeon-part") == Some("row-state") {
                                    checked_side_timestamps += 1;
                                }
                                for &ch in &nd.children {
                                    st.push(ch);
                                }
                            }
                        }
                    }
                }
            }
        }

        // Hovering over the list reveals the normal scrollbar.
        session.dispatch_pointer_move(lr.abs_rect.x + 24.0, lr.abs_rect.y + 24.0);
        session.relayout();
        let hovered_style = &session.layout.get(list_id).unwrap().style;
        assert!(
            !hovered_style.scrollbar_hidden,
            "history-list scrollbar should be visible when hovered"
        );
    }
    assert!(checked_lists >= 2, "expected main and side history-list, got {checked_lists}");
    assert!(
        checked_side_timestamps >= 4,
        "expected timestamps on side Your activity rows, got {checked_side_timestamps}"
    );

    // 2. history-title-row wrapper keeps TextOverflowCarousel titles full width.
    #[component]
    fn TitleRowHarness() -> Element {
        let ov = build_theme_override_css(&ResolvedTheme::dark_handcash());
        let scoped = SCOPED_SHEETS.as_str();
        rsx! {
            style { "{scoped}" }
            style { "{ov}" }
            div {
                class: "{ROOT_CLASSES}",
                "data-hc": "",
                "data-platform": PLATFORM,
                "data-aeon-theme": "handcash",
                "data-aeon-mode": "dark",
                style: "width: 420px; height: 240px; display: flex; flex-direction: column;",
                ul { class: "history-list",
                    li {
                        button {
                            r#type: "button",
                            class: "history-row history-row-btn",
                            div { class: "history-icon-wrap" }
                            div { class: "history-body history-progress-body",
                                div { class: "history-title-row",
                                    strong { class: "history-title",
                                        handcash_app::ui::primitives::TextOverflowCarousel {
                                            label: "Candy Cane".to_string(),
                                            class: "history-title-text".to_string(),
                                            max_fit_chars: 28,
                                        }
                                    }
                                    span { class: "dev-wallet-badge dev-wallet-badge--inline", "Dev wallet" }
                                }
                            }
                            div { class: "history-amount-block",
                                span { class: "history-amount", "+1" }
                            }
                        }
                    }
                }
            }
        }
    }
    let title_session = AeonNativeSession::new(TitleRowHarness, 420.0, 240.0);
    let title_text_id = title_session
        .tree
        .nodes
        .iter()
        .flatten()
        .find(|n| has_cls(n, "history-title-text"))
        .map(|n| n.id)
        .expect("history-title-text");
    let tr = title_session.layout.get(title_text_id).unwrap().abs_rect;
    assert!(
        tr.width >= 50.0 && tr.height >= 12.0,
        "history-title-row collapsed title width: {tr:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}



