//! Headless Scroll viewport compound component projecting [`ScrollSnapshot`].
//!
//! Derived geometry snapshot (`aeon_core::get_scroll_snapshot`), no statechart machine.
//! Automatically observes real DOM `scroll` and `ResizeObserver` events on Web/Desktop
//! runtimes and cleanly falls back to `initial_metrics` under SSR.

use aeon_core::{
    anatomy::scroll as sc, get_scroll_snapshot, part_attrs, AttrOptions, ScrollMetrics,
    ScrollSnapshot,
};
use dioxus::prelude::*;

use crate::dom::{attr_str, next_uid, use_scroll_observer};

#[derive(Clone, Copy)]
pub struct ScrollHandle {
    snapshot: Signal<ScrollSnapshot>,
    viewport_id: CopyValue<String>,
}

impl ScrollHandle {
    pub fn snapshot(&self) -> ScrollSnapshot {
        self.snapshot.read().clone()
    }

    pub fn viewport_id(&self) -> String {
        self.viewport_id.read().clone()
    }

    pub fn update(&self, metrics: ScrollMetrics) {
        let next = get_scroll_snapshot(metrics);
        let mut s = self.snapshot;
        if *s.peek() != next {
            s.set(next);
        }
    }
}

pub fn use_scroll_context() -> ScrollHandle {
    use_context::<ScrollHandle>()
}

#[component]
pub fn Root(
    #[props(default)] initial_metrics: ScrollMetrics,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let snapshot = use_signal(|| get_scroll_snapshot(initial_metrics));
    let base = use_hook(|| next_uid("scroll"));
    let viewport_id = use_hook(|| CopyValue::new(format!("{base}-viewport")));
    let ctx = use_context_provider(|| ScrollHandle {
        snapshot,
        viewport_id,
    });
    let snap = ctx.snapshot();
    let attrs = part_attrs(
        sc::SCOPE,
        sc::ROOT,
        AttrOptions::new().state(snap.state_attr),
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

#[component]
pub fn Viewport(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = use_scroll_context();
    let user_id = attr_str(&attributes, "id");
    let resolved_id = user_id.clone().unwrap_or_else(|| ctx.viewport_id());

    use_scroll_observer(
        resolved_id.clone(),
        Callback::new(move |metrics| ctx.update(metrics)),
    );

    let snap = ctx.snapshot();
    let attrs = part_attrs(
        sc::SCOPE,
        sc::VIEWPORT,
        AttrOptions::new().state(snap.state_attr),
    );
    let generated_id = user_id.is_none().then_some(resolved_id);

    rsx! {
        div {
            id: generated_id,
            "data-aeon-scroll": "",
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
    let attrs = part_attrs(sc::SCOPE, sc::CONTENT, AttrOptions::new());
    rsx! {
        div {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            ..attributes,
            {children}
        }
    }
}
