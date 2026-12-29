//! Headless Progress bar compound component (`idle | loading | complete`).

use aeon_core::{anatomy::progress as pg, part_attrs, AttrOptions};
use dioxus::prelude::*;

#[derive(Clone, Copy)]
struct ProgressCtx {
    percent: f64,
    indeterminate: bool,
    state: &'static str,
}

#[component]
pub fn Root(
    #[props(default)] value: Option<f64>,
    #[props(default = 100.0)] max: f64,
    #[props(default)] indeterminate: bool,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let (state, percent) = if indeterminate {
        ("loading", 0.0)
    } else if let Some(v) = value {
        let pct = if max > 0.0 {
            ((v / max) * 100.0).clamp(0.0, 100.0)
        } else {
            0.0
        };
        if pct >= 100.0 {
            ("complete", 100.0)
        } else if pct > 0.0 {
            ("loading", pct)
        } else {
            ("idle", 0.0)
        }
    } else {
        ("idle", 0.0)
    };

    use_context_provider(|| ProgressCtx {
        percent,
        indeterminate,
        state,
    });
    let attrs = part_attrs(pg::SCOPE, pg::ROOT, AttrOptions::new().state(state));

    rsx! {
        div {
            role: "progressbar",
            aria_valuemin: "0",
            aria_valuemax: "{max}",
            aria_valuenow: (!indeterminate).then(|| format!("{}", value.unwrap_or(0.0))),
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            "data-indeterminate": indeterminate.then_some(""),
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Track(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = use_context::<ProgressCtx>();
    let attrs = part_attrs(pg::SCOPE, pg::TRACK, AttrOptions::new().state(ctx.state));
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
pub fn Range(#[props(extends = GlobalAttributes)] attributes: Vec<Attribute>) -> Element {
    let ctx = use_context::<ProgressCtx>();
    let attrs = part_attrs(pg::SCOPE, pg::RANGE, AttrOptions::new().state(ctx.state));
    let style = (!ctx.indeterminate).then(|| format!("--aeon-progress: {}%;", ctx.percent));
    rsx! {
        div {
            style: style,
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            "data-indeterminate": ctx.indeterminate.then_some(""),
            ..attributes,
        }
    }
}

#[component]
pub fn Label(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let attrs = part_attrs(pg::SCOPE, pg::LABEL, AttrOptions::new());
    rsx! {
        span {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            ..attributes,
            {children}
        }
    }
}
