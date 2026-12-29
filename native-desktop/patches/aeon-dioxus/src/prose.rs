//! Headless Prose rich-text container primitive.

use aeon_core::{anatomy::prose as ps, part_attrs, AttrOptions};
use dioxus::prelude::*;

#[component]
pub fn Root(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let attrs = part_attrs(ps::SCOPE, ps::ROOT, AttrOptions::new());
    rsx! {
        article {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            ..attributes,
            {children}
        }
    }
}
