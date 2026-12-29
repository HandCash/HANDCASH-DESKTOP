//! Headless Separator primitive (`horizontal | vertical`).

use aeon_core::{anatomy::separator as sep, part_attrs, AttrOptions};
use dioxus::prelude::*;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum SeparatorOrientation {
    #[default]
    Horizontal,
    Vertical,
}

impl SeparatorOrientation {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Horizontal => "horizontal",
            Self::Vertical => "vertical",
        }
    }
}

#[component]
pub fn Root(
    #[props(default)] orientation: SeparatorOrientation,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
) -> Element {
    let attrs = part_attrs(
        sep::SCOPE,
        sep::ROOT,
        AttrOptions::new().state(orientation.as_str()),
    );
    rsx! {
        div {
            role: "separator",
            aria_orientation: orientation.as_str(),
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            ..attributes,
        }
    }
}
