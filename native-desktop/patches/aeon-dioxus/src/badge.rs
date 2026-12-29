//! Headless Badge primitive for compact inline status & label pills.

use aeon_core::{part_attrs, AttrOptions};
use dioxus::prelude::*;

pub use aeon_core::anatomy::badge::{ROOT, SCOPE};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum BadgeVariant {
    #[default]
    Default,
    Accent,
    Success,
    Warning,
    Danger,
}

impl BadgeVariant {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Accent => "accent",
            Self::Success => "success",
            Self::Warning => "warning",
            Self::Danger => "danger",
        }
    }
}

#[component]
pub fn Root(
    #[props(default)] variant: BadgeVariant,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let attrs = part_attrs(SCOPE, ROOT, AttrOptions::new());
    rsx! {
        span {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-variant": variant.as_str(),
            ..attributes,
            {children}
        }
    }
}
