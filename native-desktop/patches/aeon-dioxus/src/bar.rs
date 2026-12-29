//! Headless three-zone Bar layout primitive (`leading | center | trailing | seam`).

use aeon_core::{anatomy::bar as br, part_attrs, AttrOptions};
use dioxus::prelude::*;

#[component]
pub fn Root(
    #[props(into, default)] state: Option<String>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let mut opts = AttrOptions::new();
    if let Some(s) = state {
        opts = opts.state(s);
    }
    let attrs = part_attrs(br::SCOPE, br::ROOT, opts);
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
