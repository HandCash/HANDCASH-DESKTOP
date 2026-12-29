//! Headless Button compound component projecting [`ButtonLifecycleState`] from props.
//!
//! `button::Root` does not own a machine; wire `ButtonLifecycleMachine` via `use_aeon_machine`
//! in app/demo code and pass `status` into `button::Root`.

use aeon_core::{anatomy::button as btn, part_attrs, AttrOptions};
use aeon_primitives::ButtonLifecycleState;
use dioxus::prelude::*;

pub type ButtonStatus = ButtonLifecycleState;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ButtonVariant {
    #[default]
    Solid,
    Outline,
    Ghost,
}

impl ButtonVariant {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Solid => "solid",
            Self::Outline => "outline",
            Self::Ghost => "ghost",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ButtonSize {
    Xs,
    Sm,
    #[default]
    Md,
    Lg,
}

impl ButtonSize {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Xs => "xs",
            Self::Sm => "sm",
            Self::Md => "md",
            Self::Lg => "lg",
        }
    }
}

#[component]
pub fn Root(
    #[props(default)] variant: ButtonVariant,
    #[props(default)] size: ButtonSize,
    #[props(default)] status: ButtonStatus,
    #[props(default)] disabled: bool,
    #[props(into, default)] button_type: Option<String>,
    #[props(default)] onclick: Option<EventHandler<MouseEvent>>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let resolved_status = if disabled {
        ButtonStatus::Disabled
    } else {
        status
    };
    let is_busy = resolved_status == ButtonStatus::Pending;
    // Success is terminal until RESET — keep data-aeon-state="success" while blocking input.
    let is_locked = resolved_status == ButtonStatus::Success;
    let is_disabled = disabled || is_busy || is_locked || resolved_status == ButtonStatus::Disabled;

    let attrs = part_attrs(
        btn::SCOPE,
        btn::ROOT,
        AttrOptions::new()
            .state(resolved_status.as_str())
            .disabled(is_disabled),
    );

    let html_type = button_type.unwrap_or_else(|| "button".to_string());

    rsx! {
        button {
            r#type: html_type,
            disabled: is_disabled,
            aria_busy: is_busy.then_some("true"),
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            "data-aeon-variant": variant.as_str(),
            "data-aeon-size": size.as_str(),
            "data-disabled": attrs.disabled,
            onclick: move |evt| {
                if !is_disabled {
                    if let Some(handler) = onclick {
                        handler.call(evt);
                    }
                }
            },
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Label(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let attrs = part_attrs(btn::SCOPE, btn::LABEL, AttrOptions::new());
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
pub fn Icon(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let attrs = part_attrs(btn::SCOPE, btn::ICON, AttrOptions::new());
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
pub fn Group(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let attrs = part_attrs(btn::SCOPE, btn::GROUP, AttrOptions::new());
    rsx! {
        div {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            ..attributes,
            {children}
        }
    }
}
