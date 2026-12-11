// Copyright HandCash. Licensed under the Apache License, Version 2.0.
#![cfg(feature = "aeon")]

use aeon_native::HeadlessRenderer;
use handcash_app::ux_simulator::{built_in_ux_flows, run_ux_flow, CapturedVisualFrame, FlowRunReport};

fn format_report_failures(rep: &FlowRunReport) -> String {
    let mut lines = Vec::new();
    for step in &rep.steps {
        if step.is_clean() {
            continue;
        }
        lines.push(format!(
            "  step '{}': action={:?} state={:?} overflow={:?} invalid={} collapsed={:?} overlap={:?} unpainted={:?} focus={:?} tabs={:?} visual={:?} scopes={:?}",
            step.step_id,
            step.action_errors,
            step.state_errors,
            step.layout_overflows,
            step.invalid_rects,
            step.collapsed_controls,
            step.sibling_overlaps,
            step.unpainted_images,
            step.focus_safety_issues,
            step.tab_selection_issues,
            step.visual_issues,
            step.active_scopes,
        ));
    }
    format!(
        "flow '{}' ({}@{}x{}) failed with {} issues:\n{}",
        rep.flow_id,
        rep.theme,
        rep.width,
        rep.height,
        rep.total_issues,
        lines.join("\n")
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn ux_flows_pass_statechart_and_layout_invariants_desktop_and_compact() {
    tokio::task::block_in_place(|| {
        let flows = built_in_ux_flows();
        assert!(!flows.is_empty(), "must have built-in UX flows");
        let mut failures = Vec::new();
        let flow_filter = std::env::var("UX_FLOW_FILTER").ok();
        for spec in &flows {
            if let Some(ref f) = flow_filter {
                if !spec.id.contains(f) {
                    continue;
                }
            }
            for &(width, height) in &[(1120u32, 820u32), (420u32, 820u32)] {
                let (rep, _) = run_ux_flow(spec, "dark", width, height, None, None)
                    .unwrap_or_else(|e| panic!("flow {} crashed: {e}", spec.id));
                if !rep.passed {
                    failures.push(format_report_failures(&rep));
                }
            }
        }
        assert!(
            failures.is_empty(),
            "UX flow invariant failures:\n{}",
            failures.join("\n\n")
        );
    });
}

#[tokio::test(flavor = "multi_thread")]
async fn ux_flows_render_cleanly_with_dark_and_light_theme_contrast() {
    tokio::task::block_in_place(|| {
        let mut renderer =
            HeadlessRenderer::new().expect("HeadlessRenderer::new must succeed");
        let flows = built_in_ux_flows();
        let mut frames: Vec<CapturedVisualFrame> = Vec::new();
        let mut failures = Vec::new();
        for spec in &flows {
            for theme in ["dark", "light"] {
                let (rep, captured) =
                    run_ux_flow(spec, theme, 1120, 820, Some(&mut renderer), None)
                        .unwrap_or_else(|e| panic!("visual flow {} ({theme}) crashed: {e}", spec.id));
                if !rep.passed {
                    failures.push(format_report_failures(&rep));
                }
                frames.extend(captured);
            }
        }
        assert!(
            failures.is_empty(),
            "Visual UX flow failures:\n{}",
            failures.join("\n\n")
        );
        assert!(!frames.is_empty(), "must capture visual checkpoints");
        let mut contrast_failures = Vec::new();
        for dark in frames.iter().filter(|f| f.theme == "dark") {
            if let Some(light) = frames.iter().find(|f| {
                f.theme == "light"
                    && f.flow_id == dark.flow_id
                    && f.step_id == dark.step_id
                    && f.width == dark.width
            }) {
                let diff = dark.frame.diff_ratio(&light.frame, 12).unwrap_or(0.0);
                if diff < 0.10 {
                    contrast_failures.push(format!(
                        "{}/{}@{}px dark vs light diff_ratio={diff:.3} < 0.10",
                        dark.flow_id, dark.step_id, dark.width
                    ));
                }
            }
        }
        assert!(
            contrast_failures.is_empty(),
            "Theme contrast failures:\n{}",
            contrast_failures.join("\n")
        );
    });
}

#[tokio::test(flavor = "multi_thread")]
async fn collectables_upper_bound_collection_scrolls_desktop_and_compact() {
    use handcash_app::ux_simulator::{
        CollectablesSeed, FlowStep, SimAction, StateExpectation, UxFlowSpec, VaultSeed,
    };
    tokio::task::block_in_place(|| {
        let spec = UxFlowSpec {
            id: "collect-scroll-upper-bound".into(),
            description: "Upper-bound Collectables: expand 40-item collection, wheel-scroll grid & list, load more, scroll to bottom".into(),
            vault: VaultSeed::Unlocked {
                handle: "kindred-social-enterprise".into(),
                password: "sim-pass".into(),
                multi_account: false,
                extra_accounts: 0,
                claimed_handle: Some("kindred-social-enterprise".into()),
                with_friends: false,
                friends_count: 0,
                initial_permission: None,
                collectables: CollectablesSeed::UpperBound,
            },
            steps: vec![
                FlowStep {
                    id: "open-collect".into(),
                    action: Some(SimAction::ClickTab { title: "Collect".into() }),
                    expect: vec![StateExpectation::present("collectables")],
                    capture_visual: false,
                },
                FlowStep {
                    id: "expand-first-collection".into(),
                    action: Some(SimAction::ClickClass { class: "collect-collection-trigger".into() }),
                    expect: vec![StateExpectation::in_state("collectables", "grid")],
                    capture_visual: false,
                },
                FlowStep {
                    id: "wheel-scroll-grid-down".into(),
                    action: Some(SimAction::WheelScroll {
                        scope: Some("collectables".into()),
                        class: "nav-section-scroll-body".into(),
                        dy: -160.0,
                        ticks: 4,
                    }),
                    expect: vec![StateExpectation::in_state("collectables", "grid")],
                    capture_visual: false,
                },
                FlowStep {
                    id: "load-more-in-collection".into(),
                    action: Some(SimAction::ClickText { text: "Show more (".into() }),
                    expect: vec![StateExpectation::in_state("collectables", "grid")],
                    capture_visual: false,
                },
                FlowStep {
                    id: "wheel-scroll-grid-to-bottom".into(),
                    action: Some(SimAction::WheelScroll {
                        scope: Some("collectables".into()),
                        class: "nav-section-scroll-body".into(),
                        dy: -240.0,
                        ticks: 24,
                    }),
                    expect: vec![StateExpectation::in_state("collectables", "grid")],
                    capture_visual: false,
                },
                FlowStep {
                    id: "click-last-shelf-at-bottom".into(),
                    action: Some(SimAction::ClickText { text: "02333333…333333".into() }),
                    expect: vec![StateExpectation::in_state("collectables", "grid")],
                    capture_visual: false,
                },
                FlowStep {
                    id: "reopen-first-shelf-after-collapse-clamp".into(),
                    action: Some(SimAction::ClickText { text: "02111111…111111".into() }),
                    expect: vec![StateExpectation::in_state("collectables", "grid")],
                    capture_visual: false,
                },
                FlowStep {
                    id: "switch-to-list-view".into(),
                    action: Some(SimAction::ClickTitle { title: "List view".into() }),
                    expect: vec![StateExpectation::in_state("collectables", "list")],
                    capture_visual: false,
                },
                FlowStep {
                    id: "wheel-scroll-list-down".into(),
                    action: Some(SimAction::WheelScroll {
                        scope: Some("collectables".into()),
                        class: "nav-section-scroll-body".into(),
                        dy: -240.0,
                        ticks: 24,
                    }),
                    expect: vec![StateExpectation::in_state("collectables", "list")],
                    capture_visual: false,
                },
                FlowStep {
                    id: "click-last-shelf-in-list".into(),
                    action: Some(SimAction::ClickText { text: "02333333…333333".into() }),
                    expect: vec![StateExpectation::in_state("collectables", "list")],
                    capture_visual: false,
                },
                FlowStep {
                    id: "reopen-first-shelf-in-list".into(),
                    action: Some(SimAction::ClickText { text: "02111111…111111".into() }),
                    expect: vec![StateExpectation::in_state("collectables", "list")],
                    capture_visual: false,
                },
            ],
        };
        let mut failures = Vec::new();
        for &(width, height) in &[(1120u32, 820u32), (760u32, 820u32), (420u32, 820u32)] {
            let (rep, _) = run_ux_flow(&spec, "dark", width, height, None, None)
                .unwrap_or_else(|e| panic!("flow crashed: {e}"));
            if !rep.passed {
                failures.push(format_report_failures(&rep));
            }
        }
        assert!(
            failures.is_empty(),
            "Collectables upper-bound scroll failures:\n{}",
            failures.join("\n\n")
        );
    });
}
