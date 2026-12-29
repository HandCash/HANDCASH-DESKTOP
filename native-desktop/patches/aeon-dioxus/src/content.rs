//! Headless Content region compound component driven by [`ContentRegionMachine`] or `state` prop.
//!
//! Status slots only render for the active face (`idle | pending | empty | error | ready | loadingMore | success`).

use aeon_core::{anatomy::content as ct, part_attrs, AttrOptions};
use aeon_primitives::{ContentRegionEvent, ContentRegionMachine, ContentRegionState};
use dioxus::prelude::*;

use crate::hooks::{use_aeon_machine, use_synced_prop, AeonMachineHandle};

#[derive(Clone, Copy)]
pub struct ContentHandle {
    machine: AeonMachineHandle<ContentRegionMachine>,
    prop_state: Signal<Option<ContentRegionState>>,
}

impl ContentHandle {
    pub fn state(&self) -> ContentRegionState {
        (self.prop_state)().unwrap_or_else(|| self.machine.state())
    }

    pub fn error(&self) -> Option<String> {
        self.machine.context().error
    }

    pub fn send(&self, event: ContentRegionEvent) {
        self.machine.send(event);
    }
}

pub fn use_content_context() -> ContentHandle {
    use_context::<ContentHandle>()
}

#[component]
pub fn Root(
    #[props(default)] state: Option<ContentRegionState>,
    #[props(default)] machine: Option<AeonMachineHandle<ContentRegionMachine>>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let internal = use_aeon_machine::<ContentRegionMachine>();
    let resolved = machine.unwrap_or(internal);
    let prop_state_sig = use_synced_prop(state);

    let ctx = use_context_provider(|| ContentHandle {
        machine: resolved,
        prop_state: prop_state_sig,
    });
    let st = ctx.state();
    let attrs = part_attrs(ct::SCOPE, ct::ROOT, AttrOptions::new().state(st.as_str()));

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

#[component]
pub fn Toolbar(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let attrs = part_attrs(ct::SCOPE, ct::TOOLBAR, AttrOptions::new());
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
    let ctx = use_content_context();
    let st = ctx.state();
    if !matches!(
        st,
        ContentRegionState::Ready | ContentRegionState::LoadingMore | ContentRegionState::Success
    ) {
        return rsx! {};
    }
    let attrs = part_attrs(ct::SCOPE, ct::BODY, AttrOptions::new().state(st.as_str()));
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

#[component]
pub fn Pending(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = use_content_context();
    if ctx.state() != ContentRegionState::Pending {
        return rsx! {};
    }
    let attrs = part_attrs(ct::SCOPE, ct::PENDING, AttrOptions::new().state("pending"));
    rsx! {
        div {
            role: "status",
            aria_busy: "true",
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Empty(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = use_content_context();
    if ctx.state() != ContentRegionState::Empty {
        return rsx! {};
    }
    let attrs = part_attrs(ct::SCOPE, ct::EMPTY, AttrOptions::new().state("empty"));
    rsx! {
        div {
            role: "status",
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Error(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = use_content_context();
    if ctx.state() != ContentRegionState::Error {
        return rsx! {};
    }
    let attrs = part_attrs(ct::SCOPE, ct::ERROR, AttrOptions::new().state("error"));
    rsx! {
        div {
            role: "alert",
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Success(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = use_content_context();
    if ctx.state() != ContentRegionState::Success {
        return rsx! {};
    }
    let attrs = part_attrs(ct::SCOPE, ct::SUCCESS, AttrOptions::new().state("success"));
    rsx! {
        div {
            role: "status",
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Sentinel(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    #[props(default)] children: Option<Element>,
) -> Element {
    let ctx = use_content_context();
    let st = ctx.state();
    if !matches!(st, ContentRegionState::Ready | ContentRegionState::LoadingMore) {
        return rsx! {};
    }
    let attrs = part_attrs(ct::SCOPE, ct::SENTINEL, AttrOptions::new().state(st.as_str()));
    rsx! {
        div {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            ..attributes,
            if let Some(children) = children {
                {children}
            }
        }
    }
}
