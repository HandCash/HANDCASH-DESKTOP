//! Headless Prompt confirmation surface (`pending | confirming | dismissed | confirmed`).

use aeon_core::{anatomy::prompt as pr, part_attrs, AttrOptions};
use dioxus::prelude::*;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum PromptStatus {
    #[default]
    Pending,
    Confirming,
    Dismissed,
    Confirmed,
}

impl PromptStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Confirming => "confirming",
            Self::Dismissed => "dismissed",
            Self::Confirmed => "confirmed",
        }
    }
}

#[component]
pub fn Root(
    #[props(default)] status: PromptStatus,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let attrs = part_attrs(pr::SCOPE, pr::ROOT, AttrOptions::new().state(status.as_str()));
    rsx! {
        div {
            role: "alertdialog",
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Eyebrow(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let attrs = part_attrs(pr::SCOPE, pr::EYEBROW, AttrOptions::new());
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
pub fn Verb(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let attrs = part_attrs(pr::SCOPE, pr::VERB, AttrOptions::new());
    rsx! {
        span {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Recipient(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let attrs = part_attrs(pr::SCOPE, pr::RECIPIENT, AttrOptions::new());
    rsx! {
        span {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Amount(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let attrs = part_attrs(pr::SCOPE, pr::AMOUNT, AttrOptions::new());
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
pub fn Effect(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let attrs = part_attrs(pr::SCOPE, pr::EFFECT, AttrOptions::new());
    rsx! {
        p {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Meta(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let attrs = part_attrs(pr::SCOPE, pr::META, AttrOptions::new());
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
    let attrs = part_attrs(pr::SCOPE, pr::ACTIONS, AttrOptions::new());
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
pub fn Primary(
    #[props(default)] onclick: Option<EventHandler<MouseEvent>>,
    #[props(default)] disabled: bool,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let attrs = part_attrs(pr::SCOPE, pr::PRIMARY, AttrOptions::new().disabled(disabled));
    rsx! {
        button {
            r#type: "button",
            disabled: disabled,
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-disabled": attrs.disabled,
            onclick: move |evt| {
                if !disabled {
                    if let Some(cb) = onclick {
                        cb.call(evt);
                    }
                }
            },
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Secondary(
    #[props(default)] onclick: Option<EventHandler<MouseEvent>>,
    #[props(default)] disabled: bool,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let attrs = part_attrs(pr::SCOPE, pr::SECONDARY, AttrOptions::new().disabled(disabled));
    rsx! {
        button {
            r#type: "button",
            disabled: disabled,
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-disabled": attrs.disabled,
            onclick: move |evt| {
                if !disabled {
                    if let Some(cb) = onclick {
                        cb.call(evt);
                    }
                }
            },
            ..attributes,
            {children}
        }
    }
}
