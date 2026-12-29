//! Headless collapsible split-view Panel compound component driven by [`PanelMachine`].

use aeon_core::{anatomy::panel as pn, part_attrs, AttrOptions};
use aeon_primitives::{PanelContext, PanelEvent, PanelMachine};
use dioxus::prelude::*;

use crate::hooks::{use_aeon_machine_with, AeonMachineHandle};

#[derive(Clone, Copy)]
pub struct PanelHandle {
    machine: AeonMachineHandle<PanelMachine>,
}

impl PanelHandle {
    pub fn is_expanded(&self) -> bool {
        self.machine.state().is_expanded()
    }

    pub fn send(&self, event: PanelEvent) {
        self.machine.send(event);
    }
}

pub fn use_panel_context() -> PanelHandle {
    use_context::<PanelHandle>()
}

#[component]
pub fn Group(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let attrs = part_attrs(pn::SCOPE, pn::GROUP, AttrOptions::new());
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
pub fn Root(
    #[props(default = true)] default_expanded: bool,
    #[props(default)] machine: Option<AeonMachineHandle<PanelMachine>>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let internal = use_aeon_machine_with::<PanelMachine>(PanelContext {
        expanded: default_expanded,
    });
    let resolved = machine.unwrap_or(internal);
    let ctx = use_context_provider(|| PanelHandle { machine: resolved });
    let attrs = part_attrs(
        pn::SCOPE,
        pn::ROOT,
        AttrOptions::new().state(if ctx.is_expanded() {
            "expanded"
        } else {
            "collapsed"
        }),
    );

    rsx! {
        section {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Trigger(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = use_panel_context();
    let expanded = ctx.is_expanded();
    let attrs = part_attrs(
        pn::SCOPE,
        pn::TRIGGER,
        AttrOptions::new().state(if expanded { "expanded" } else { "collapsed" }),
    );
    rsx! {
        button {
            r#type: "button",
            aria_expanded: if expanded { "true" } else { "false" },
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            onclick: move |_| ctx.send(PanelEvent::Toggle),
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Label(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = use_panel_context();
    let attrs = part_attrs(
        pn::SCOPE,
        pn::LABEL,
        AttrOptions::new().state(if ctx.is_expanded() {
            "expanded"
        } else {
            "collapsed"
        }),
    );
    rsx! {
        span {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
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
    let ctx = use_panel_context();
    if !ctx.is_expanded() {
        return rsx! {};
    }
    let attrs = part_attrs(pn::SCOPE, pn::CONTENT, AttrOptions::new().state("expanded"));
    rsx! {
        div {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            ..attributes,
            {children}
        }
    }
}
