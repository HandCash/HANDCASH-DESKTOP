//! Headless Nav compound component driven by [`TabsMachine`].

use aeon_core::{anatomy::nav as nv, part_attrs, AttrOptions};
use aeon_primitives::{TabsContext, TabsEvent, TabsMachine};
use dioxus::prelude::*;

use crate::hooks::{use_aeon_machine_with, use_prop_ref, use_synced_prop, AeonMachineHandle};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum NavOrientation {
    #[default]
    Horizontal,
    Vertical,
}

impl NavOrientation {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Horizontal => "horizontal",
            Self::Vertical => "vertical",
        }
    }
}

#[derive(Clone, Copy)]
pub struct NavHandle {
    machine: AeonMachineHandle<TabsMachine>,
    controlled_value: Signal<Option<String>>,
    on_value_change: CopyValue<Option<EventHandler<String>>>,
}

impl NavHandle {
    pub fn value(&self) -> String {
        self.controlled_value
            .read()
            .clone()
            .unwrap_or_else(|| self.machine.context().value)
    }

    pub fn select(&self, next: impl Into<String>) {
        let next = next.into();
        if next.is_empty() || self.value() == next {
            return;
        }
        if self.controlled_value.peek().is_some() {
            if let Some(cb) = (self.on_value_change)() {
                cb.call(next);
            }
        } else {
            self.machine.send(TabsEvent::Select(next));
            let resolved = self.machine.peek_snapshot().context.value;
            if let Some(cb) = (self.on_value_change)() {
                cb.call(resolved);
            }
        }
    }
}

pub fn use_nav_context() -> NavHandle {
    use_context::<NavHandle>()
}

#[component]
pub fn Root(
    #[props(into, default)] value: Option<String>,
    #[props(into, default)] default_value: String,
    #[props(default)] orientation: NavOrientation,
    #[props(default)] on_value_change: Option<EventHandler<String>>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let initial = value.clone().unwrap_or(default_value);
    let machine = use_aeon_machine_with::<TabsMachine>(TabsContext::new(initial));
    let controlled_sig = use_synced_prop(value.clone());
    let on_change_ref = use_prop_ref(on_value_change);

    use_effect(use_reactive((&value,), move |(value,)| {
        if let Some(v) = value {
            if machine.peek_snapshot().context.value != v {
                machine.send(TabsEvent::SetValue(v));
            }
        }
    }));

    use_context_provider(|| NavHandle {
        machine,
        controlled_value: controlled_sig,
        on_value_change: on_change_ref,
    });
    let attrs = part_attrs(nv::SCOPE, nv::ROOT, AttrOptions::new());

    rsx! {
        nav {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-orientation": orientation.as_str(),
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Item(
    #[props(into)] value: String,
    #[props(default)] disabled: bool,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = use_nav_context();
    let active = !disabled && ctx.value() == value;
    let state = if disabled {
        "disabled"
    } else if active {
        "active"
    } else {
        "inactive"
    };
    let attrs = part_attrs(
        nv::SCOPE,
        nv::ITEM,
        AttrOptions::new()
            .state(state)
            .disabled(disabled)
            .highlighted(active),
    );

    rsx! {
        button {
            r#type: "button",
            disabled: disabled,
            aria_current: active.then_some("page"),
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            "data-disabled": attrs.disabled,
            "data-highlighted": attrs.highlighted,
            onclick: move |_| {
                if !disabled {
                    ctx.select(value.clone());
                }
            },
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Indicator(#[props(extends = GlobalAttributes)] attributes: Vec<Attribute>) -> Element {
    let attrs = part_attrs(nv::SCOPE, nv::INDICATOR, AttrOptions::new());
    rsx! {
        span {
            aria_hidden: "true",
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            ..attributes,
        }
    }
}

#[component]
pub fn Label(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let attrs = part_attrs(nv::SCOPE, nv::LABEL, AttrOptions::new());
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
    let attrs = part_attrs(nv::SCOPE, nv::ICON, AttrOptions::new());
    rsx! {
        span {
            aria_hidden: "true",
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Badge(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let attrs = part_attrs(nv::SCOPE, nv::BADGE, AttrOptions::new());
    rsx! {
        span {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            ..attributes,
            {children}
        }
    }
}
