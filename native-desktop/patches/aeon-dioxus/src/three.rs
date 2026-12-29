//! Headless 3D viewport compound component (`idle | loading | ready | failed`).
//!
//! `three::Root` projects a [`SceneLoadState`] prop (mirroring `button::Root` — wire
//! `SceneLoadMachine` via `use_aeon_machine` in app code and pass `status` in).
//! Under SSR or while `status != SceneLoadState::Ready`, `three::Fallback` renders.

use aeon_core::{anatomy::three as th, part_attrs, AttrOptions};
use aeon_primitives::SceneLoadState;
use dioxus::prelude::*;

#[derive(Clone, Copy)]
struct ThreeCtx {
    status: Signal<SceneLoadState>,
}

#[component]
pub fn Root(
    #[props(default)] status: SceneLoadState,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let mut status_sig = use_signal(|| status);
    use_effect(use_reactive((&status,), move |(next,)| {
        if *status_sig.peek() != next {
            status_sig.set(next);
        }
    }));
    use_context_provider(|| ThreeCtx { status: status_sig });
    let attrs = part_attrs(
        th::SCOPE,
        th::ROOT,
        AttrOptions::new().state(status.as_str()),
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
    #[props(default = "default".to_string())] surface_id: String,
    #[props(default)] onmousedown: Option<EventHandler<MouseEvent>>,
    #[props(default)] onmouseup: Option<EventHandler<MouseEvent>>,
    #[props(default)] onmousemove: Option<EventHandler<MouseEvent>>,
    #[props(default)] onmouseleave: Option<EventHandler<MouseEvent>>,
    #[props(default)] onwheel: Option<EventHandler<WheelEvent>>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let attrs = part_attrs(th::SCOPE, th::VIEWPORT, AttrOptions::new());
    rsx! {
        div {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-gpu-surface": surface_id,
            onmousedown: move |evt| {
                if let Some(cb) = &onmousedown {
                    cb.call(evt);
                }
            },
            onmouseup: move |evt| {
                if let Some(cb) = &onmouseup {
                    cb.call(evt);
                }
            },
            onmousemove: move |evt| {
                if let Some(cb) = &onmousemove {
                    cb.call(evt);
                }
            },
            onmouseleave: move |evt| {
                if let Some(cb) = &onmouseleave {
                    cb.call(evt);
                }
            },
            onwheel: move |evt| {
                if let Some(cb) = &onwheel {
                    cb.call(evt);
                }
            },
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Fallback(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = use_context::<ThreeCtx>();
    if (ctx.status)() == SceneLoadState::Ready {
        return rsx! {};
    }
    let attrs = part_attrs(
        th::SCOPE,
        th::FALLBACK,
        AttrOptions::new().state((ctx.status)().as_str()),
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
