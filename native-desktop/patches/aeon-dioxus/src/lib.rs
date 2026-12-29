//! # aeon-dioxus
//!
//! Headless, renderer-agnostic Dioxus components driven by [`aeon_primitives`] statecharts.
//! Every component projects snapshots onto `data-aeon-scope`, `data-aeon-part`, and `data-aeon-state`.

pub mod accordion;
pub mod app_nav;
pub mod app_shell;
pub mod async_region;
pub mod avatar;
pub mod badge;
pub mod bar;
pub mod brochure;
pub mod button;
pub mod checkbox;
pub mod clipboard;
pub mod combobox;
pub mod content;
pub mod dialog;
pub mod dom;
pub mod field;
pub mod file_upload;
pub mod hooks;
pub mod list_row;
pub mod menu;
pub mod metric_strip;
pub mod nav;
pub mod panel;
pub mod pin_input;
pub mod play_surface;
pub mod popover;
pub mod progress;
pub mod prompt;
pub mod prose;
pub mod radio_group;
pub mod range_slider;
pub mod scroll;
pub mod segment_group;
pub mod select;
pub mod separator;
pub mod slider;
pub mod sound;
pub mod status_banner;
pub mod sticky_bar;
pub mod switch;
pub mod tabs;
pub mod three;
pub mod toast;
pub mod tooltip;

pub use aeon_core;
pub use aeon_primitives;
pub use dom::install_native_popups;
pub use hooks::{
    use_aeon_machine, use_aeon_machine_with, use_layout_mode, use_prop_ref, use_synced_prop,
    AeonMachineHandle,
};
pub use sound::{configure_sounds, play_sound, sound_settings};

#[cfg(test)]
mod tests {
    use super::*;
    use aeon_core::ScrollMetrics;
    use aeon_primitives::{
        AppNavChild, AppNavEvent, AsyncEvent, ButtonLifecycleState, ContentRegionState, FieldEvent,
        FileUploadEvent, RangeThumb, StickyBarState,
    };
    use dioxus::prelude::*;

    fn render_html(app: fn() -> Element) -> String {
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
        dioxus_ssr::render(&dom)
    }

    #[test]
    fn switch_renders_data_aeon_attrs_and_aria() {
        fn app() -> Element {
            rsx! {
                switch::Root {
                    default_checked: true,
                    switch::Control { switch::Thumb {} }
                    switch::Label { "Dark mode" }
                }
            }
        }
        let html = render_html(app);
        assert!(html.contains("data-aeon-scope=\"switch\""), "{html}");
        assert!(html.contains("data-aeon-part=\"root\""), "{html}");
        assert!(html.contains("data-aeon-part=\"control\""), "{html}");
        assert!(html.contains("data-aeon-part=\"thumb\""), "{html}");
        assert!(html.contains("data-aeon-state=\"checked idle\""), "{html}");
        assert!(html.contains("role=\"switch\""), "{html}");
        assert!(html.contains("aria-checked=\"true\""), "{html}");
    }

    #[test]
    fn checkbox_renders_checked_indicator_and_aria() {
        fn app() -> Element {
            rsx! {
                checkbox::Root {
                    default_checked: true,
                    checkbox::Control { checkbox::Indicator {} }
                    checkbox::Label { "Accept terms" }
                }
            }
        }
        let html = render_html(app);
        assert!(html.contains("data-aeon-scope=\"checkbox\""), "{html}");
        assert!(html.contains("role=\"checkbox\""), "{html}");
        assert!(html.contains("aria-checked=\"true\""), "{html}");
        assert!(html.contains("data-aeon-part=\"indicator\""), "{html}");
    }

    #[test]
    fn button_projects_status_and_locks_pending_and_success() {
        fn app() -> Element {
            rsx! {
                button::Group {
                    button::Root {
                        variant: button::ButtonVariant::Solid,
                        size: button::ButtonSize::Md,
                        status: ButtonLifecycleState::Pending,
                        button::Label { "Saving" }
                    }
                    button::Root {
                        variant: button::ButtonVariant::Outline,
                        status: ButtonLifecycleState::Success,
                        "Saved"
                    }
                    button::Root {
                        status: ButtonLifecycleState::Failure,
                        disabled: true,
                        "Blocked"
                    }
                }
            }
        }
        let html = render_html(app);
        assert!(html.contains("data-aeon-scope=\"button\""), "{html}");
        assert!(html.contains("data-aeon-state=\"pending\""), "{html}");
        assert!(html.contains("aria-busy=\"true\""), "{html}");
        assert!(html.contains("data-aeon-state=\"success\""), "{html}");
        assert!(html.contains("data-aeon-state=\"disabled\""), "{html}");
        assert!(html.contains("data-disabled=\"\""), "{html}");
    }

    #[test]
    fn dialog_renders_closed_and_open_overlays_with_aria() {
        fn closed_app() -> Element {
            rsx! {
                dialog::Root {
                    dialog::Trigger { "Open" }
                    dialog::Backdrop {}
                    dialog::Positioner {
                        dialog::Content {
                            dialog::Title { "Hidden" }
                        }
                    }
                }
            }
        }
        let closed_html = render_html(closed_app);
        assert!(closed_html.contains("data-aeon-state=\"closed\""), "{closed_html}");
        assert!(!closed_html.contains("role=\"dialog\""), "{closed_html}");

        fn open_app() -> Element {
            rsx! {
                dialog::Root {
                    default_open: true,
                    dialog::Trigger { "Open" }
                    dialog::Backdrop {}
                    dialog::Positioner {
                        dialog::Content {
                            dialog::Title { "Confirm" }
                            dialog::Description { "Proceed?" }
                            dialog::CloseTrigger { "Close" }
                        }
                    }
                }
            }
        }
        let open_html = render_html(open_app);
        assert!(open_html.contains("data-aeon-state=\"open\""), "{open_html}");
        assert!(open_html.contains("role=\"dialog\""), "{open_html}");
        assert!(open_html.contains("aria-modal=\"true\""), "{open_html}");
        assert!(open_html.contains("aria-labelledby=\"aeon-dialog-"), "{open_html}");
        assert!(open_html.contains("data-aeon-part=\"closeTrigger\""), "{open_html}");
    }

    #[test]
    fn tabs_and_accordion_render_only_active_panels() {
        fn app() -> Element {
            rsx! {
                tabs::Root {
                    default_value: "state",
                    tabs::List {
                        tabs::Trigger { value: "overview", "Overview" }
                        tabs::Trigger { value: "state", "Statechart" }
                    }
                    tabs::Content { value: "overview", "Overview body" }
                    tabs::Content { value: "state", "Statechart body" }
                }
                accordion::Root {
                    default_value: vec!["q1".into()],
                    accordion::Item {
                        value: "q1",
                        accordion::ItemTrigger { "First" accordion::ItemIndicator {} }
                        accordion::ItemContent { "Visible answer" }
                    }
                    accordion::Item {
                        value: "q2",
                        accordion::ItemTrigger { "Second" accordion::ItemIndicator {} }
                        accordion::ItemContent { "Hidden answer" }
                    }
                }
            }
        }
        let html = render_html(app);
        assert!(html.contains("role=\"tablist\""), "{html}");
        assert!(html.contains("Statechart body"), "{html}");
        assert!(!html.contains("Overview body"), "{html}");
        assert!(html.contains("data-aeon-scope=\"accordion\""), "{html}");
        assert!(html.contains("Visible answer"), "{html}");
        assert!(!html.contains("Hidden answer"), "{html}");
    }

    #[test]
    fn floating_surfaces_share_popover_machine_contract() {
        fn app() -> Element {
            rsx! {
                popover::Root {
                    default_open: true,
                    popover::Trigger { "Info" }
                    popover::Positioner { popover::Content { "Popover body" popover::CloseTrigger { "Close" } } }
                }
                menu::Root {
                    default_open: true,
                    menu::Trigger { "Actions" }
                    menu::Positioner { menu::Content { menu::Item { value: "edit", "Edit" } menu::Separator {} } }
                }
                select::Root {
                    default_value: "rust",
                    default_open: true,
                    select::Trigger { select::Value {} select::Icon {} }
                    select::Positioner {
                        select::Content {
                            select::Item { value: "rust", label: "Rust", "Rust" }
                            select::Item { value: "ts", label: "TypeScript", "TypeScript" }
                        }
                    }
                }
                tooltip::Root {
                    default_open: true,
                    tooltip::Trigger { "Hover me" }
                    tooltip::Positioner { tooltip::Content { "Tooltip hint" } }
                }
            }
        }
        let html = render_html(app);
        assert!(html.contains("data-aeon-scope=\"popover\""), "{html}");
        assert!(html.contains("Popover body"), "{html}");
        assert!(html.contains("role=\"menu\""), "{html}");
        assert!(html.contains("role=\"listbox\""), "{html}");
        assert!(html.contains("role=\"tooltip\""), "{html}");
    }

    #[test]
    fn sliders_selection_and_feedback_components_project_states() {
        fn app() -> Element {
            let upload = use_aeon_machine::<aeon_primitives::FileUploadMachine>();
            use_hook(|| upload.send(FileUploadEvent::DropReject));
            rsx! {
                radio_group::Root {
                    default_value: "fast",
                    radio_group::Item { value: "fast", radio_group::ItemControl {} radio_group::ItemLabel { "Fast" } }
                    radio_group::Item { value: "safe", radio_group::ItemControl {} radio_group::ItemLabel { "Safe" } }
                }
                segment_group::Root {
                    default_value: "day",
                    segment_group::Item { value: "day", "Day" }
                    segment_group::Item { value: "week", "Week" }
                }
                slider::Root {
                    default_value: 40.0,
                    slider::Track { slider::Range {} slider::Thumb { aria_label: "Volume" } }
                    slider::ValueText {}
                }
                range_slider::Root {
                    default_values: [20.0, 80.0],
                    range_slider::Track {
                        range_slider::Range {}
                        range_slider::Thumb { thumb: RangeThumb::Start }
                        range_slider::Thumb { thumb: RangeThumb::End }
                    }
                    range_slider::ValueText {}
                }
                file_upload::Root {
                    machine: Some(upload),
                    file_upload::Dropzone { file_upload::Label { "Drop files" } }
                    file_upload::RejectionMessage { "Unsupported format" }
                }
                toast::Viewport {
                    toast::Root {
                        default_visible: true,
                        toast::Title { "Saved" }
                        toast::Description { "Snapshot persisted." }
                        toast::CloseTrigger {}
                    }
                }
                clipboard::Root {
                    value: "cargo add aeon-ui",
                    clipboard::Trigger { clipboard::Indicator {} }
                    clipboard::Status {}
                }
                progress::Root {
                    value: Some(65.0),
                    progress::Track { progress::Range {} }
                    progress::Label { "65%" }
                }
            }
        }
        let html = render_html(app);
        assert!(html.contains("data-aeon-scope=\"radioGroup\""), "{html}");
        assert!(html.contains("data-aeon-scope=\"segmentGroup\""), "{html}");
        assert!(html.contains("data-aeon-scope=\"slider\""), "{html}");
        assert!(html.contains("data-aeon-scope=\"rangeSlider\""), "{html}");
        assert!(html.contains("Unsupported format"), "{html}");
        assert!(html.contains("data-aeon-scope=\"toast\""), "{html}");
        assert!(html.contains("data-aeon-scope=\"clipboard\""), "{html}");
        assert!(html.contains("data-aeon-scope=\"progress\""), "{html}");
        assert!(html.contains("data-aeon-state=\"loading\""), "{html}");
    }

    #[test]
    fn app_chrome_shells_and_layout_primitives_project_correctly() {
        fn app() -> Element {
            let nav_machine = use_aeon_machine::<aeon_primitives::AppNavMachine>();
            use_hook(|| {
                nav_machine.send(AppNavEvent::SetSection("settings".into()));
                nav_machine.send(AppNavEvent::Push(AppNavChild::new("sec", "security")));
            });
            rsx! {
                app_shell::Root {
                    app_shell::Header {
                        sticky_bar::Root {
                            initial: StickyBarState::Docked,
                            sticky_bar::Leading { "Aeon" }
                            sticky_bar::Trailing { "v0.1" }
                        }
                    }
                    app_shell::Content {
                        status_banner::Root {
                            tone: status_banner::StatusTone::Success,
                            status_banner::Title { "Online" }
                        }
                        content::Root {
                            state: Some(ContentRegionState::Ready),
                            content::Body { "Loaded body" }
                            content::Pending { "Should not render" }
                        }
                        panel::Group {
                            panel::Root {
                                default_expanded: true,
                                panel::Trigger { panel::Label { "Inspector" } }
                                panel::Content { "Panel details" }
                            }
                        }
                        nav::Root {
                            default_value: "home",
                            nav::Item { value: "home", nav::Label { "Home" } }
                        }
                        app_nav::Root {
                            machine: Some(nav_machine),
                            app_nav::Rail { app_nav::Section { id: "settings", "Settings" } }
                            app_nav::Stage { app_nav::Back {} }
                        }
                        prompt::Root {
                            status: prompt::PromptStatus::Confirming,
                            prompt::Eyebrow { "Confirm" }
                            prompt::Actions { prompt::Primary { "Approve" } prompt::Secondary { "Cancel" } }
                        }
                        scroll::Root {
                            initial_metrics: ScrollMetrics {
                                scroll_top: 100.0,
                                scroll_height: 500.0,
                                client_height: 200.0,
                                scroll_width: 200.0,
                                client_width: 200.0,
                                ..Default::default()
                            },
                            scroll::Viewport { scroll::Content { "Scrollable" } }
                        }
                        separator::Root {}
                        bar::Root { bar::Leading { "Left" } bar::Trailing { "Right" } }
                        avatar::Root { avatar::Fallback { "BC" } avatar::Badge { presence: avatar::PresenceStatus::Active } }
                        list_row::Root { list_row::Label { "Row" } }
                        metric_strip::Root { metric_strip::Chip { metric_strip::Value { "19" } metric_strip::Label { "Machines" } } }
                        prose::Root { "Markdown body" }
                    }
                    app_shell::Dock { "Dock" }
                }
            }
        }
        let html = render_html(app);
        assert!(html.contains("data-aeon-scope=\"appShell\""), "{html}");
        assert!(html.contains("data-aeon-scope=\"bar\""), "{html}");
        assert!(html.contains("data-aeon-state=\"docked\""), "{html}");
        assert!(html.contains("data-aeon-scope=\"statusBanner\""), "{html}");
        assert!(html.contains("Loaded body"), "{html}");
        assert!(!html.contains("Should not render"), "{html}");
        assert!(html.contains("data-aeon-scope=\"panel\""), "{html}");
        assert!(html.contains("data-aeon-scope=\"nav\""), "{html}");
        assert!(html.contains("data-aeon-state=\"settings/security\""), "{html}");
        assert!(html.contains("data-aeon-scope=\"prompt\""), "{html}");
        assert!(html.contains("data-aeon-state=\"overflow-y between-y\""), "{html}");
        assert!(html.contains("data-aeon-scope=\"separator\""), "{html}");
        assert!(html.contains("data-aeon-scope=\"avatar\""), "{html}");
        assert!(html.contains("data-aeon-scope=\"listRow\""), "{html}");
        assert!(html.contains("data-aeon-scope=\"metricStrip\""), "{html}");
        assert!(html.contains("data-aeon-scope=\"prose\""), "{html}");
    }

    #[test]
    fn async_region_projects_track_and_stale_success_state() {
        fn app() -> Element {
            let machine = use_aeon_machine::<aeon_primitives::AsyncMachine<String>>();
            use_hook(|| {
                machine.send(AsyncEvent::Fetch);
                machine.send(AsyncEvent::Resolve("ok".into()));
                machine.send(AsyncEvent::Stale);
            });
            rsx! {
                async_region::Root {
                    machine: Some(machine),
                    async_region::Track {}
                    async_region::Readout { "Cached response" }
                    async_region::Actions {}
                }
            }
        }
        let html = render_html(app);
        assert!(html.contains("data-aeon-scope=\"async\""), "{html}");
        assert!(html.contains("data-aeon-state=\"success stale\""), "{html}");
        assert!(html.contains("data-aeon-part=\"readoutRail\""), "{html}");
        assert!(html.contains("data-aeon-state=\"success active\""), "{html}");
        assert!(html.contains("aria-current=\"step\""), "{html}");
    }

    #[test]
    fn field_projects_parallel_regions_and_invalid_message() {
        fn app() -> Element {
            let machine = use_aeon_machine::<aeon_primitives::FieldMachine>();
            use_hook(|| {
                machine.send(FieldEvent::Input);
                machine.send(FieldEvent::Validate(false));
            });
            rsx! {
                field::Root {
                    machine: Some(machine),
                    field::Label { "Email" }
                    field::Control { placeholder: "you@example.com" }
                    field::Message { "Invalid email" }
                    field::Hint { "Used for receipts" }
                }
            }
        }
        let html = render_html(app);
        assert!(html.contains("data-aeon-scope=\"field\""), "{html}");
        assert!(html.contains("data-aeon-state=\"invalid\""), "{html}");
        assert!(html.contains("data-aeon-interaction=\"dirty\""), "{html}");
        assert!(html.contains("data-aeon-validation=\"invalid\""), "{html}");
        assert!(html.contains("data-aeon-submission=\"idle\""), "{html}");
        assert!(html.contains("aria-invalid=\"true\""), "{html}");
        assert!(html.contains("role=\"alert\""), "{html}");
        assert!(html.contains("Invalid email"), "{html}");
    }

    #[test]
    fn global_attributes_forward_cleanly_across_primitives() {
        fn app() -> Element {
            rsx! {
                button::Root {
                    id: "save-btn",
                    style: "min-width: 120px;",
                    "data-testid": "primary-save",
                    "Save"
                }
                dialog::Root {
                    default_open: true,
                    "data-testid": "dlg-root",
                    dialog::Trigger { "Open" }
                    dialog::Portal {
                        dialog::Content {
                            "data-testid": "dlg-content",
                            dialog::Title { "Confirm" }
                            dialog::CloseTrigger { aria_label: "Dismiss modal", "X" }
                        }
                    }
                }
                tabs::Root {
                    default_value: "a",
                    "data-testid": "tabs-root",
                    tabs::List {
                        tabs::Trigger { value: "a", "Tab A" }
                        tabs::Trigger { value: "b", "Tab B" }
                    }
                    tabs::Content { value: "a", "Body A" }
                    tabs::Content { value: "b", "Body B" }
                }
            }
        }
        let html = render_html(app);
        assert!(html.contains("id=\"save-btn\""), "{html}");
        assert!(html.contains("style=\"min-width: 120px;\""), "{html}");
        assert!(html.contains("data-testid=\"primary-save\""), "{html}");
        assert!(html.contains("data-testid=\"dlg-root\""), "{html}");
        assert!(html.contains("data-testid=\"dlg-content\""), "{html}");
        assert!(html.contains("aria-label=\"Dismiss modal\""), "{html}");
        assert!(!html.contains("aria-label=\"Close dialog\""), "{html}");
        assert!(html.contains("data-testid=\"tabs-root\""), "{html}");
    }

    #[test]
    fn tabs_accordion_radio_and_tooltip_emit_full_aria_linkage_and_roving_tabindex() {
        fn app() -> Element {
            rsx! {
                tabs::Root {
                    default_value: "second",
                    tabs::List {
                        tabs::Trigger { value: "first", "First" }
                        tabs::Trigger { value: "second", "Second" }
                    }
                    tabs::Content { value: "first", "First panel" }
                    tabs::Content { value: "second", "Second panel" }
                }
                accordion::Root {
                    default_value: vec!["q1".into()],
                    accordion::Item {
                        value: "q1",
                        accordion::ItemTrigger { "Question 1" }
                        accordion::ItemContent { "Answer 1" }
                    }
                }
                radio_group::Root {
                    default_value: "b",
                    radio_group::Item { value: "a", radio_group::ItemControl {} radio_group::ItemLabel { "A" } }
                    radio_group::Item { value: "b", radio_group::ItemControl {} radio_group::ItemLabel { "B" } }
                }
                tooltip::Root {
                    default_open: true,
                    tooltip::Trigger { "Info" }
                    tooltip::Positioner { tooltip::Content { "Helpful tip" } }
                }
            }
        }
        let html = render_html(app);
        // Tabs linkage + roving tabindex
        assert!(html.contains("aria-controls=\"aeon-tabs-"), "{html}");
        assert!(html.contains("aria-labelledby=\"aeon-tabs-"), "{html}");
        assert!(html.contains("tabindex=\"0\""), "{html}");
        assert!(html.contains("tabindex=\"-1\""), "{html}");
        // Accordion linkage
        assert!(html.contains("aria-controls=\"aeon-accordion-"), "{html}");
        assert!(html.contains("aria-labelledby=\"aeon-accordion-"), "{html}");
        // Tooltip describedby
        assert!(html.contains("aria-describedby=\"aeon-tooltip-"), "{html}");
    }

    #[test]
    fn select_resolves_registered_labels_and_updates_live_virtual_dom() {
        use std::{cell::RefCell, rc::Rc};

        /// Test-only capture slot; props must be `PartialEq`, so compare by pointer.
        #[derive(Clone)]
        struct Capture(Rc<RefCell<Option<select::SelectHandle>>>);
        impl PartialEq for Capture {
            fn eq(&self, other: &Self) -> bool {
                Rc::ptr_eq(&self.0, &other.0)
            }
        }

        let captured = Capture(Rc::new(RefCell::new(None)));
        let cap_for_app = captured.clone();

        #[component]
        fn Probe(cap: Capture) -> Element {
            let handle = select::use_select_context();
            *cap.0.borrow_mut() = Some(handle);
            rsx! {}
        }

        let mut dom = VirtualDom::new_with_props(
            |cap: Capture| {
                rsx! {
                    select::Root {
                        default_value: "wasm",
                        default_open: true,
                        Probe { cap }
                        select::Trigger { select::Value {} select::Icon {} }
                        select::Positioner {
                            select::Content {
                                select::Item { value: "rust", label: "Rust Native", "Rust Native" }
                                select::Item { value: "wasm", label: "WebAssembly", "WebAssembly" }
                            }
                        }
                    }
                }
            },
            cap_for_app,
        );
        dom.rebuild_in_place();

        // Register items and verify label resolution + keyboard highlight + choose transitions live.
        let handle = captured.0.borrow().expect("select handle captured");
        dom.in_scope(dioxus_core::ScopeId::ROOT, || {
            handle.register_item(select::SelectItemEntry {
                value: "rust".into(),
                label: Some("Rust Native".into()),
                disabled: false,
            });
            handle.register_item(select::SelectItemEntry {
                value: "wasm".into(),
                label: Some("WebAssembly".into()),
                disabled: false,
            });
        });
        dom.render_immediate(&mut dioxus_core::NoOpMutations);
        let html = dioxus_ssr::render(&dom);
        assert!(html.contains(">WebAssembly</span>"), "initial label should resolve: {html}");
        assert!(html.contains("aria-controls=\"aeon-select-"), "{html}");

        // Move highlight and verify aria-activedescendant updates.
        dom.in_scope(dioxus_core::ScopeId::ROOT, || handle.move_highlight(1));
        dom.render_immediate(&mut dioxus_core::NoOpMutations);
        let html_highlighted = dioxus_ssr::render(&dom);
        assert!(
            html_highlighted.contains("aria-activedescendant=\"aeon-select-"),
            "{html_highlighted}"
        );

        // Choose first option and verify closed state + updated value label.
        dom.in_scope(dioxus_core::ScopeId::ROOT, || handle.choose("rust".into(), None));
        dom.render_immediate(&mut dioxus_core::NoOpMutations);
        let html_after = dioxus_ssr::render(&dom);
        assert!(html_after.contains("data-aeon-state=\"closed\""), "{html_after}");
        assert!(html_after.contains(">Rust Native</span>"), "{html_after}");
    }

    #[test]
    fn badge_combobox_and_pin_input_render_canonical_attributes() {
        fn app() -> Element {
            rsx! {
                badge::Root { variant: badge::BadgeVariant::Success, "Live" }
                combobox::Root {
                    default_open: true,
                    combobox::Input { placeholder: "Search assets..." }
                    combobox::Icon {}
                    combobox::Content {
                        combobox::Item { value: "rust", label: "Rust", "Rust" }
                        combobox::Item { value: "usd", label: "USD", "USD" }
                        combobox::Empty { "No matches" }
                    }
                }
                pin_input::Root {
                    length: 4,
                    pin_input::Input { index: 0 }
                    pin_input::Input { index: 1 }
                    pin_input::Input { index: 2 }
                    pin_input::Input { index: 3 }
                }
            }
        }
        let html = render_html(app);
        assert!(html.contains("data-aeon-scope=\"badge\""), "{html}");
        assert!(html.contains("data-aeon-variant=\"success\""), "{html}");
        assert!(html.contains("data-aeon-scope=\"combobox\""), "{html}");
        assert!(html.contains("role=\"combobox\""), "{html}");
        assert!(html.contains("data-aeon-scope=\"pinInput\""), "{html}");
        assert!(html.contains("autocomplete=\"one-time-code\""), "{html}");
    }

    #[test]
    fn three_renders_state_attrs_and_ssr_fallback() {
        fn app() -> Element {
            rsx! {
                three::Root {
                    status: aeon_primitives::SceneLoadState::Failed,
                    "data-testid": "scene-failed",
                    three::Viewport { surface_id: "main-3d" }
                    three::Fallback { "3D fallback" }
                }
                three::Root {
                    status: aeon_primitives::SceneLoadState::Ready,
                    "data-testid": "scene-ready",
                    three::Viewport { surface_id: "ready-3d" }
                    three::Fallback { "Should hide when ready" }
                }
            }
        }
        let html = render_html(app);
        assert!(html.contains("data-aeon-scope=\"three\""), "{html}");
        assert!(html.contains("data-aeon-part=\"root\""), "{html}");
        assert!(html.contains("data-aeon-part=\"viewport\""), "{html}");
        assert!(html.contains("data-aeon-part=\"fallback\""), "{html}");
        assert!(html.contains("data-aeon-state=\"failed\""), "{html}");
        assert!(html.contains("data-aeon-state=\"ready\""), "{html}");
        assert!(html.contains("data-aeon-gpu-surface=\"main-3d\""), "{html}");
        assert!(html.contains("3D fallback"), "{html}");
        assert!(!html.contains("Should hide when ready"), "{html}");
    }


    #[test]
    fn p0_anatomy_and_progress_indeterminate_contract() {
        assert_eq!(badge::SCOPE, aeon_core::anatomy::badge::SCOPE);
        assert_eq!(badge::ROOT, aeon_core::anatomy::badge::ROOT);

        fn indeterminate_app() -> Element {
            rsx! {
                progress::Root {
                    indeterminate: true,
                    progress::Track { progress::Range {} }
                }
            }
        }
        let indet_html = render_html(indeterminate_app);
        assert!(indet_html.contains("data-indeterminate"), "{indet_html}");
        assert!(!indet_html.contains("width: 40%"), "{indet_html}");
        assert!(!indet_html.contains("--aeon-progress:"), "{indet_html}");

        fn determinate_40_app() -> Element {
            rsx! {
                progress::Root {
                    value: Some(40.0),
                    max: 100.0,
                    progress::Track { progress::Range {} }
                }
            }
        }
        let det_html = render_html(determinate_40_app);
        assert!(!det_html.contains("data-indeterminate"), "{det_html}");
        assert!(det_html.contains("--aeon-progress: 40%;"), "{det_html}");

        fn shell_and_select_app() -> Element {
            rsx! {
                app_shell::Root {
                    app_shell::Header { "H" }
                    app_shell::Subheader { "S" }
                    app_shell::Body {
                        app_shell::Aside { "A" }
                        app_shell::Content {
                            select::Root {
                                default_open: true,
                                select::Trigger { select::Value { placeholder: "Pick" } }
                                select::Backdrop {}
                                select::Positioner {
                                    select::Content {
                                        select::Group { "Group A" }
                                        select::Item { value: "a", "Alpha" }
                                    }
                                }
                            }
                        }
                    }
                    app_shell::Dock { "D" }
                }
            }
        }
        let html = render_html(shell_and_select_app);
        assert!(html.contains("data-aeon-scope=\"appShell\" data-aeon-part=\"subheader\""), "{html}");
        assert!(html.contains("data-aeon-scope=\"appShell\" data-aeon-part=\"body\""), "{html}");
        assert!(html.contains("data-aeon-scope=\"appShell\" data-aeon-part=\"dock\""), "{html}");
        assert!(html.contains("data-aeon-scope=\"select\" data-aeon-part=\"backdrop\""), "{html}");
        assert!(html.contains("data-aeon-scope=\"select\" data-aeon-part=\"group\""), "{html}");
    }

    #[test]
    fn p1_headless_components_project_css_custom_properties() {
        fn app() -> Element {
            rsx! {
                progress::Root {
                    value: Some(40.0),
                    progress::Track { progress::Range {} }
                }
                progress::Root {
                    indeterminate: true,
                    progress::Track { progress::Range {} }
                }
                slider::Root {
                    default_value: 35.0,
                    slider::Track { slider::Range {} slider::Thumb {} }
                }
                range_slider::Root {
                    default_values: [20.0, 75.0],
                    range_slider::Track {
                        range_slider::Range {}
                        range_slider::Thumb { thumb: RangeThumb::Start }
                        range_slider::Thumb { thumb: RangeThumb::End }
                    }
                }
                sticky_bar::Root {
                    offset_px: 48.0,
                    sticky_bar::Leading { "Top" }
                }
            }
        }
        let html = render_html(app);
        assert!(html.contains("--aeon-progress: 40%;"), "{html}");
        assert!(html.contains("data-indeterminate"), "{html}");
        assert!(html.contains("--aeon-slider-value: 35%;"), "{html}");
        assert!(html.contains("--aeon-range-start: 20%; --aeon-range-size: 55%;"), "{html}");
        assert!(html.contains("--aeon-range-value: 20%;"), "{html}");
        assert!(html.contains("--aeon-range-value: 75%;"), "{html}");
        assert!(html.contains("--aeon-sticky-offset: 48px;"), "{html}");
        assert!(!html.contains("style=\"width:"), "{html}");
        assert!(!html.contains("style=\"left:"), "{html}");
        assert!(!html.contains("style=\"top:"), "{html}");
    }

    #[test]
    fn app_shell_projects_closed_enums_and_inset_aware_overlays() {
        fn app() -> Element {
            let insets = aeon_core::ViewportInsets::new(52.0, 0.0, 56.0, 240.0);
            rsx! {
                app_shell::Root {
                    aside: aeon_primitives::AsideState::Rail,
                    dock_edge: aeon_primitives::DockEdge::Left,
                    layout_mode: Some(aeon_core::LayoutMode::Wide),
                    insets: Some(insets),
                    app_shell::Header { "Header" }
                    app_shell::Subheader { "Sub" }
                    app_shell::Aside { "Nav" }
                    app_shell::Content { "Workspace" }
                    app_shell::Footer { "Footer" }
                    app_shell::Dock { "Dock" }
                    toast::Viewport {
                        placement: toast::ToastPlacement::BottomEnd,
                        toast::Root {
                            default_visible: true,
                            toast::Title { "Saved" }
                        }
                    }
                    dialog::Root {
                        default_open: true,
                        dialog::Portal {
                            dialog::Backdrop {}
                            dialog::Positioner {
                                dialog::Content {
                                    dialog::Title { "Confirm" }
                                }
                            }
                        }
                    }
                }
            }
        }
        let html = render_html(app);
        assert!(html.contains("data-aeon-layout-mode=\"wide\""), "{html}");
        assert!(html.contains("data-aeon-aside=\"rail\""), "{html}");
        assert!(html.contains("data-aeon-dock-edge=\"left\""), "{html}");
        assert!(html.contains("data-aeon-overlay=\"none\""), "{html}");
        assert!(html.contains("--aeon-inset-top: 52px;"), "{html}");
        assert!(html.contains("--aeon-inset-bottom: 56px;"), "{html}");
        assert!(html.contains("--aeon-inset-left: 240px;"), "{html}");
        assert!(html.contains("data-aeon-scope=\"appShell\" data-aeon-part=\"aside\" data-aeon-state=\"rail\""), "{html}");
    }

    #[test]
    fn sticky_bar_and_play_surface_project_state_and_layout_vars() {
        fn app() -> Element {
            rsx! {
                sticky_bar::Root {
                    initial: StickyBarState::Floating,
                    offset_px: 12.0,
                    sticky_bar::Leading { "Title" }
                    sticky_bar::Seam {}
                }
                play_surface::Root {
                    mode: Some(aeon_core::LayoutMode::Compact),
                    composition: aeon_core::LayoutComposition::Stack,
                    play_surface::Mat {
                        play_surface::Region {
                            bounds: Some(aeon_core::NormRect::new(10.0, 90.0, 20.0, 80.0)),
                            "Arena"
                        }
                        play_surface::Entity {
                            position: Some(aeon_core::NormPoint::new(50.0, 75.0)),
                            "Token"
                        }
                    }
                }
            }
        }
        let html = render_html(app);
        assert!(html.contains("--aeon-sticky-offset: 12px;"), "{html}");
        assert!(html.contains("data-aeon-scope=\"bar\" data-aeon-part=\"root\" data-aeon-state=\"floating\""), "{html}");
        assert!(html.contains("data-aeon-scope=\"bar\" data-aeon-part=\"seam\""), "{html}");
        assert!(html.contains("data-aeon-scope=\"play\" data-aeon-part=\"root\""), "{html}");
        assert!(html.contains("data-aeon-layout-mode=\"compact\""), "{html}");
        assert!(html.contains("data-aeon-layout-composition=\"stack\""), "{html}");
        assert!(html.contains("--aeon-play-left: 10%; --aeon-play-top: 20%; --aeon-play-width: 80%; --aeon-play-height: 60%;"), "{html}");
        assert!(html.contains("--aeon-entity-x: 50%; --aeon-entity-y: 25%;"), "{html}");
    }
}
