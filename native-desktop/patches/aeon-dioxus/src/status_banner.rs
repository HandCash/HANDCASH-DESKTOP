//! Headless StatusBanner compound component (`tone`, optional `status`).

use aeon_core::{anatomy::status_banner as sb, part_attrs, AttrOptions};
use dioxus::prelude::*;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum StatusTone {
    #[default]
    Info,
    Success,
    Warning,
    Danger,
}

impl StatusTone {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Success => "success",
            Self::Warning => "warning",
            Self::Danger => "danger",
        }
    }
}

#[component]
pub fn Root(
    #[props(default)] tone: StatusTone,
    #[props(into, default)] status: Option<String>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let state = match status {
        Some(ref s) if !s.is_empty() => format!("{} {s}", tone.as_str()),
        _ => tone.as_str().to_string(),
    };
    let attrs = part_attrs(sb::SCOPE, sb::ROOT, AttrOptions::new().state(state));
    let role = match tone {
        StatusTone::Danger | StatusTone::Warning => "alert",
        StatusTone::Info | StatusTone::Success => "status",
    };

    rsx! {
        div {
            role: role,
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Copy(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let attrs = part_attrs(sb::SCOPE, sb::COPY, AttrOptions::new());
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
pub fn Title(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let attrs = part_attrs(sb::SCOPE, sb::TITLE, AttrOptions::new());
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
    let attrs = part_attrs(sb::SCOPE, sb::BODY, AttrOptions::new());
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
pub fn Actions(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let attrs = part_attrs(sb::SCOPE, sb::ACTIONS, AttrOptions::new());
    rsx! {
        div {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            ..attributes,
            {children}
        }
    }
}
