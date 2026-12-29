//! Headless SegmentGroup compound component driven by [`TabsMachine`].

use aeon_core::{anatomy::segment_group as sg, part_attrs, AttrOptions};
use aeon_primitives::{TabsContext, TabsEvent, TabsMachine};
use dioxus::prelude::*;

use crate::hooks::{use_aeon_machine_with, use_prop_ref, use_synced_prop, AeonMachineHandle};

#[derive(Clone, Copy)]
pub struct SegmentGroupHandle {
    machine: AeonMachineHandle<TabsMachine>,
    controlled_value: Signal<Option<String>>,
    on_value_change: CopyValue<Option<EventHandler<String>>>,
}

impl SegmentGroupHandle {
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

pub fn use_segment_group_context() -> SegmentGroupHandle {
    use_context::<SegmentGroupHandle>()
}

#[component]
pub fn Root(
    #[props(into, default)] value: Option<String>,
    #[props(into, default)] default_value: String,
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

    use_context_provider(|| SegmentGroupHandle {
        machine,
        controlled_value: controlled_sig,
        on_value_change: on_change_ref,
    });
    let attrs = part_attrs(sg::SCOPE, sg::ROOT, AttrOptions::new());

    rsx! {
        div {
            role: "radiogroup",
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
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
    let ctx = use_segment_group_context();
    let selected = ctx.value() == value;
    let attrs = part_attrs(
        sg::SCOPE,
        sg::ITEM,
        AttrOptions::new()
            .state(if selected { "selected" } else { "unselected" })
            .disabled(disabled)
            .highlighted(selected),
    );

    rsx! {
        button {
            r#type: "button",
            role: "radio",
            aria_checked: if selected { "true" } else { "false" },
            disabled: disabled,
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
