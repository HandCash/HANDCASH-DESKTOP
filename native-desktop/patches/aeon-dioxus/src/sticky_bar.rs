//! Headless StickyBar compound component driven by [`StickyBarMachine`] (uses `bar` anatomy).

use aeon_core::{anatomy::bar as br, part_attrs, AttrOptions};
use aeon_primitives::{StickyBarContext, StickyBarEvent, StickyBarMachine, StickyBarState};
use dioxus::prelude::*;

use crate::dom::merge_style_attr;
use crate::hooks::{use_aeon_machine_with, AeonMachineHandle};

#[derive(Clone, Copy)]
pub struct StickyBarHandle {
    machine: AeonMachineHandle<StickyBarMachine>,
}

impl StickyBarHandle {
    pub fn state(&self) -> StickyBarState {
        self.machine.state()
    }

    pub fn offset_px(&self) -> f64 {
        self.machine.context().offset_px
    }

    pub fn send(&self, event: StickyBarEvent) {
        self.machine.send(event);
    }
}

pub fn use_sticky_bar_context() -> StickyBarHandle {
    use_context::<StickyBarHandle>()
}

#[component]
pub fn Root(
    #[props(default)] initial: StickyBarState,
    #[props(default = 0.0)] offset_px: f64,
    #[props(default)] machine: Option<AeonMachineHandle<StickyBarMachine>>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let internal = use_aeon_machine_with::<StickyBarMachine>(StickyBarContext { offset_px, initial });
    let resolved = machine.unwrap_or(internal);
    let ctx = use_context_provider(|| StickyBarHandle { machine: resolved });
    let st = ctx.state();
    let offset = ctx.offset_px();
    let attrs = part_attrs(br::SCOPE, br::ROOT, AttrOptions::new().state(st.as_str()));
    let (merged_style, rest_attrs) =
        merge_style_attr(Some(format!("--aeon-sticky-offset: {offset}px;")), attributes);

    rsx! {
        div {
            style: merged_style,
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            ..rest_attrs,
            {children}
        }
    }
}

#[component]
pub fn Leading(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let attrs = part_attrs(br::SCOPE, br::LEADING, AttrOptions::new());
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
pub fn Center(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let attrs = part_attrs(br::SCOPE, br::CENTER, AttrOptions::new());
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
pub fn Trailing(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let attrs = part_attrs(br::SCOPE, br::TRAILING, AttrOptions::new());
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
pub fn Seam(#[props(extends = GlobalAttributes)] attributes: Vec<Attribute>) -> Element {
    let attrs = part_attrs(br::SCOPE, br::SEAM, AttrOptions::new());
    rsx! {
        div {
            aria_hidden: "true",
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            ..attributes,
        }
    }
}
