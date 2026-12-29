//! Headless Grid-first AppShell compound component driven by [`AppShellMachine`].
//!
//! Projects closed enums ([`LayoutMode`], [`AsideState`], [`DockEdge`], [`AppShellOverlay`])
//! onto `data-aeon-*` attributes and optional `--aeon-inset-*` CSS custom properties.

use aeon_core::{
    anatomy::app_shell as sh, part_attrs, AttrOptions, LayoutMode, ViewportInsets,
};
use aeon_primitives::{
    AppShellContext, AppShellEvent, AppShellMachine, AppShellOverlay, AppShellState, AsideState,
    DockEdge,
};
use dioxus::prelude::*;

use crate::dom::{merge_style_attr, use_layout_mode_observer};
use crate::hooks::{use_aeon_machine_with, use_synced_prop, AeonMachineHandle};

#[derive(Clone, Copy)]
pub struct AppShellHandle {
    machine: AeonMachineHandle<AppShellMachine>,
    insets: Signal<Option<ViewportInsets>>,
}

impl AppShellHandle {
    pub fn state(&self) -> AppShellState {
        self.machine.state()
    }

    pub fn is_overlay_open(&self) -> bool {
        self.machine.state().is_overlay_open()
    }

    pub fn overlay(&self) -> AppShellOverlay {
        self.machine.context().overlay
    }

    pub fn dock_visible(&self) -> bool {
        self.machine.context().dock_visible
    }

    pub fn dock_edge(&self) -> DockEdge {
        self.machine.context().dock_edge
    }

    pub fn layout_mode(&self) -> LayoutMode {
        self.machine.context().layout_mode
    }

    pub fn aside(&self) -> AsideState {
        self.machine.context().aside
    }

    pub fn insets(&self) -> Option<ViewportInsets> {
        (self.insets)()
    }

    pub fn send(&self, event: AppShellEvent) {
        self.machine.send(event);
    }

    pub fn set_aside(&self, aside: AsideState) {
        self.machine.send(AppShellEvent::SetAside(aside));
    }

    pub fn toggle_aside(&self) {
        self.machine.send(AppShellEvent::ToggleAside);
    }

    pub fn cycle_aside(&self) {
        self.machine.send(AppShellEvent::CycleAside);
    }

    pub fn set_dock_edge(&self, edge: DockEdge) {
        self.machine.send(AppShellEvent::SetDockEdge(edge));
    }

    pub fn set_layout_mode(&self, mode: LayoutMode) {
        self.machine.send(AppShellEvent::SetLayoutMode(mode));
    }

    pub fn open_overlay(&self, kind: AppShellOverlay) {
        self.machine.send(AppShellEvent::OpenOverlayKind(kind));
    }

    pub fn close_overlay(&self) {
        self.machine.send(AppShellEvent::CloseOverlay);
    }
}

pub fn use_app_shell_context() -> AppShellHandle {
    use_context::<AppShellHandle>()
}

pub fn try_use_app_shell_context() -> Option<AppShellHandle> {
    try_use_context::<AppShellHandle>()
}

#[component]
pub fn Root(
    #[props(default = true)] dock_visible: bool,
    #[props(default)] dock_edge: DockEdge,
    #[props(default)] aside: AsideState,
    #[props(default)] layout_mode: Option<LayoutMode>,
    #[props(default = true)] observe_layout_mode: bool,
    #[props(default)] compact_query: Option<String>,
    #[props(default)] insets: Option<ViewportInsets>,
    #[props(default)] machine: Option<AeonMachineHandle<AppShellMachine>>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let initial_mode = layout_mode.unwrap_or(LayoutMode::Wide);
    let internal = use_aeon_machine_with::<AppShellMachine>(AppShellContext {
        dock_visible,
        dock_edge,
        layout_mode: initial_mode,
        aside,
        overlay: AppShellOverlay::None,
    });
    let resolved = machine.unwrap_or(internal);
    let insets_sig = use_synced_prop(insets);

    use_effect(use_reactive((&layout_mode,), move |(mode,)| {
        if let Some(m) = mode {
            if resolved.peek_snapshot().context.layout_mode != m {
                resolved.send(AppShellEvent::SetLayoutMode(m));
            }
        }
    }));

    use_layout_mode_observer(
        compact_query,
        layout_mode.is_none() && observe_layout_mode,
        Callback::new(move |mode| {
            resolved.send(AppShellEvent::SetLayoutMode(mode));
        }),
    );

    let ctx = use_context_provider(|| AppShellHandle {
        machine: resolved,
        insets: insets_sig,
    });
    let attrs = part_attrs(
        sh::SCOPE,
        sh::ROOT,
        AttrOptions::new().state(ctx.state().as_str()),
    );
    let inset_prefix = insets.map(|i| i.to_css_vars());
    let (merged_style, rest_attrs) = merge_style_attr(inset_prefix, attributes);

    rsx! {
        div {
            style: merged_style,
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            "data-aeon-layout-mode": ctx.layout_mode().as_str(),
            "data-aeon-aside": ctx.aside().as_str(),
            "data-aeon-dock": if ctx.dock_visible() { "visible" } else { "hidden" },
            "data-aeon-dock-edge": ctx.dock_edge().as_str(),
            "data-aeon-overlay": ctx.overlay().as_str(),
            ..rest_attrs,
            {children}
        }
    }
}

#[component]
pub fn Header(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let attrs = part_attrs(sh::SCOPE, sh::HEADER, AttrOptions::new());
    rsx! {
        header {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Subheader(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let attrs = part_attrs(sh::SCOPE, sh::SUBHEADER, AttrOptions::new());
    rsx! {
        div {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Body(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let attrs = part_attrs(sh::SCOPE, sh::BODY, AttrOptions::new());
    rsx! {
        div {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Content(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = use_app_shell_context();
    let attrs = part_attrs(
        sh::SCOPE,
        sh::CONTENT,
        AttrOptions::new().state(ctx.state().as_str()),
    );
    rsx! {
        main {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Aside(
    #[props(default)] state: Option<AsideState>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = try_use_app_shell_context();
    let resolved_state = state
        .or_else(|| ctx.map(|c| c.aside()))
        .unwrap_or(AsideState::Open);
    let layout_mode = ctx.map(|c| c.layout_mode().as_str());
    let attrs = part_attrs(
        sh::SCOPE,
        sh::ASIDE,
        AttrOptions::new().state(resolved_state.as_str()),
    );
    rsx! {
        aside {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            "data-aeon-layout-mode": layout_mode,
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Footer(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let attrs = part_attrs(sh::SCOPE, sh::FOOTER, AttrOptions::new());
    rsx! {
        footer {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Dock(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = use_app_shell_context();
    if !ctx.dock_visible() {
        return rsx! {};
    }
    let attrs = part_attrs(sh::SCOPE, sh::DOCK, AttrOptions::new().state("visible"));
    rsx! {
        nav {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            "data-aeon-dock-edge": ctx.dock_edge().as_str(),
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Scrim(#[props(extends = GlobalAttributes)] attributes: Vec<Attribute>) -> Element {
    let ctx = use_app_shell_context();
    if !ctx.is_overlay_open() {
        return rsx! {};
    }
    let attrs = part_attrs(sh::SCOPE, sh::SCRIM, AttrOptions::new().state("overlayOpen"));
    rsx! {
        div {
            aria_hidden: "true",
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            "data-aeon-overlay": ctx.overlay().as_str(),
            onclick: move |_| ctx.send(AppShellEvent::CloseOverlay),
            ..attributes,
        }
    }
}
