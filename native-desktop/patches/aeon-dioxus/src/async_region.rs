//! Headless Async data-region compound component driven by [`AsyncMachine`].
//!
//! `Track` is an optional totality/debug rail for demos; product UIs project faces
//! via `Readout` / `async_status_to_content_state`.

use aeon_core::{anatomy::async_region as ar, part_attrs, part_only_attrs, AttrOptions};
use aeon_primitives::{
    async_state_attr, AsyncEvent, AsyncLifecycleState, AsyncMachine, ASYNC_LIFECYCLE_STATES,
};
use dioxus::prelude::*;

use crate::hooks::{use_aeon_machine, AeonMachineHandle};

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct AsyncHandle {
    machine: AeonMachineHandle<AsyncMachine<String>>,
}

impl AsyncHandle {
    pub fn status(&self) -> AsyncLifecycleState {
        self.machine.state()
    }

    pub fn data(&self) -> Option<String> {
        self.machine.context().data
    }

    pub fn error(&self) -> Option<String> {
        self.machine.context().error
    }

    pub fn stale(&self) -> bool {
        self.machine.context().stale
    }

    pub fn state_attr(&self) -> String {
        async_state_attr(self.status(), self.stale())
    }

    pub fn send(&self, event: AsyncEvent<String>) {
        self.machine.send(event);
    }
}

pub fn use_async_context() -> AsyncHandle {
    use_context::<AsyncHandle>()
}

#[component]
pub fn Root(
    #[props(default)] machine: Option<AeonMachineHandle<AsyncMachine<String>>>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let internal = use_aeon_machine::<AsyncMachine<String>>();
    let resolved = machine.unwrap_or(internal);
    let handle = use_context_provider(|| AsyncHandle { machine: resolved });
    let attrs = part_attrs(
        ar::SCOPE,
        ar::ROOT,
        AttrOptions::new().state(handle.state_attr()),
    );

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

fn segment_phase(index: usize, active_index: Option<usize>) -> &'static str {
    match active_index {
        None => "future",
        Some(active) if index == active => "active",
        Some(active) if index < active => "past",
        Some(_) => "future",
    }
}

#[component]
pub fn Track(
    #[props(default)] states: Option<Vec<&'static str>>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
) -> Element {
    let ctx = use_async_context();
    let status_str = ctx.status().as_str();
    let items: Vec<&'static str> = states.unwrap_or_else(|| ASYNC_LIFECYCLE_STATES.to_vec());
    let active_index = items.iter().position(|s| *s == status_str);
    let track_attrs = part_only_attrs(ar::TRACK, AttrOptions::new());
    let style = format!("--aeon-state-track-count: {};", items.len());

    rsx! {
        div {
            role: "list",
            aria_label: "Async lifecycle states",
            style: style,
            "data-aeon-part": track_attrs.part,
            ..attributes,
            for (index, state_id) in items.iter().copied().enumerate() {
                {
                    let phase = segment_phase(index, active_index);
                    let seg_attrs = part_only_attrs(
                        ar::SEGMENT,
                        AttrOptions::new().states(&[state_id, phase]),
                    );
                    rsx! {
                        span {
                            key: "{state_id}",
                            role: "listitem",
                            aria_current: (phase == "active").then_some("step"),
                            title: state_id,
                            "data-aeon-part": seg_attrs.part,
                            "data-aeon-state": seg_attrs.state,
                            "{state_id}"
                        }
                    }
                }
            }
        }
    }
}

#[component]
pub fn Readout(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    #[props(default)] children: Option<Element>,
) -> Element {
    let ctx = use_async_context();
    let attrs = part_attrs(
        ar::SCOPE,
        ar::READOUT,
        AttrOptions::new().state(ctx.state_attr()),
    );
    let rail_attrs = part_only_attrs(ar::READOUT_RAIL, AttrOptions::new());
    let body_attrs = part_only_attrs(ar::READOUT_BODY, AttrOptions::new());

    rsx! {
        div {
            role: "status",
            aria_live: "polite",
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            ..attributes,
            span {
                aria_hidden: "true",
                "data-aeon-part": rail_attrs.part,
            }
            div {
                "data-aeon-part": body_attrs.part,
                if let Some(children) = children {
                    {children}
                }
            }
        }
    }
}

#[component]
pub fn Actions(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let attrs = part_only_attrs(ar::ACTIONS, AttrOptions::new());

    rsx! {
        div {
            "data-aeon-part": attrs.part,
            ..attributes,
            {children}
        }
    }
}
