//! Headless Tabs compound component driven by [`TabsMachine`].
//!
//! Includes `aria-controls` / `aria-labelledby` linkage, roving `tabindex`,
//! and `ArrowLeft`/`ArrowRight`/`Home`/`End` keyboard navigation.

use aeon_core::{anatomy::tabs as tb, part_attrs, AttrOptions};
use aeon_primitives::{TabsContext, TabsEvent, TabsMachine};
use dioxus::prelude::*;

use crate::dom::{focus_element_by_id, next_uid};
use crate::hooks::{use_aeon_machine_with, use_prop_ref, use_synced_prop, AeonMachineHandle};

#[derive(Clone, Copy)]
pub struct TabsHandle {
    machine: AeonMachineHandle<TabsMachine>,
    controlled_value: Signal<Option<String>>,
    on_value_change: CopyValue<Option<EventHandler<String>>>,
    items: Signal<Vec<String>>,
    base_id: CopyValue<String>,
}

impl TabsHandle {
    pub fn value(&self) -> String {
        self.controlled_value
            .read()
            .clone()
            .unwrap_or_else(|| self.machine.context().value)
    }

    pub fn trigger_id(&self, value: &str) -> String {
        format!("{}-tab-{value}", self.base_id.read())
    }

    pub fn panel_id(&self, value: &str) -> String {
        format!("{}-panel-{value}", self.base_id.read())
    }

    pub fn register_tab(&self, value: String) {
        let mut list = self.items;
        if list.peek().iter().any(|v| v == &value) {
            return;
        }
        list.with_mut(|vec| vec.push(value));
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

    pub fn move_focus(&self, current: &str, delta: isize) {
        let items = self.items.peek().clone();
        if items.is_empty() {
            return;
        }
        let idx = items.iter().position(|v| v == current).unwrap_or(0);
        let next_idx = (idx as isize + delta).rem_euclid(items.len() as isize) as usize;
        let next_val = items[next_idx].clone();
        self.select(next_val.clone());
        focus_element_by_id(&self.trigger_id(&next_val));
    }

    pub fn focus_edge(&self, first: bool) {
        let items = self.items.peek().clone();
        let target = if first { items.first() } else { items.last() };
        if let Some(val) = target {
            self.select(val.clone());
            focus_element_by_id(&self.trigger_id(val));
        }
    }
}

pub fn use_tabs_context() -> TabsHandle {
    use_context::<TabsHandle>()
}

#[component]
pub fn Root(
    #[props(into, default)] value: Option<String>,
    #[props(into, default)] default_value: String,
    #[props(default)] on_value_change: Option<EventHandler<String>>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let initial_val = value.clone().unwrap_or(default_value);
    let machine = use_aeon_machine_with::<TabsMachine>(TabsContext::new(initial_val));
    let controlled_sig = use_synced_prop(value.clone());
    let on_change_ref = use_prop_ref(on_value_change);
    let items = use_signal(Vec::<String>::new);
    let base_id = use_hook(|| CopyValue::new(next_uid("tabs")));

    use_effect(use_reactive((&value,), move |(value,)| {
        if let Some(v) = value {
            if machine.peek_snapshot().context.value != v {
                machine.send(TabsEvent::SetValue(v));
            }
        }
    }));

    use_context_provider(|| TabsHandle {
        machine,
        controlled_value: controlled_sig,
        on_value_change: on_change_ref,
        items,
        base_id,
    });

    let attrs = part_attrs(tb::SCOPE, tb::ROOT, AttrOptions::new());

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
pub fn List(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let attrs = part_attrs(tb::SCOPE, tb::LIST, AttrOptions::new());
    rsx! {
        div {
            role: "tablist",
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Trigger(
    #[props(into)] value: String,
    #[props(default)] onclick: Option<EventHandler<MouseEvent>>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = use_tabs_context();
    let reg_val = value.clone();
    use_effect(use_reactive((&reg_val,), move |(val,)| {
        ctx.register_tab(val);
    }));

    let selected = ctx.value() == value;
    let trigger_id = ctx.trigger_id(&value);
    let panel_id = ctx.panel_id(&value);
    let attrs = part_attrs(
        tb::SCOPE,
        tb::TRIGGER,
        AttrOptions::new()
            .state(if selected { "selected" } else { "unselected" })
            .highlighted(selected),
    );
    let click_val = value.clone();
    let key_val = value.clone();

    rsx! {
        button {
            id: trigger_id,
            r#type: "button",
            role: "tab",
            aria_selected: if selected { "true" } else { "false" },
            aria_controls: panel_id,
            tabindex: if selected { "0" } else { "-1" },
            "data-selected": selected.then_some(""),
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            "data-highlighted": attrs.highlighted,
            onclick: move |evt| {
                if let Some(cb) = onclick {
                    cb.call(evt);
                }
                ctx.select(click_val.clone());
            },
            onkeydown: move |evt: KeyboardEvent| match evt.key() {
                Key::ArrowRight => {
                    evt.prevent_default();
                    ctx.move_focus(&key_val, 1);
                }
                Key::ArrowLeft => {
                    evt.prevent_default();
                    ctx.move_focus(&key_val, -1);
                }
                Key::Home => {
                    evt.prevent_default();
                    ctx.focus_edge(true);
                }
                Key::End => {
                    evt.prevent_default();
                    ctx.focus_edge(false);
                }
                _ => {}
            },
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Content(
    #[props(into)] value: String,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = use_tabs_context();
    if ctx.value() != value {
        return rsx! {};
    }
    let attrs = part_attrs(tb::SCOPE, tb::CONTENT, AttrOptions::new().state("active"));

    rsx! {
        div {
            id: ctx.panel_id(&value),
            role: "tabpanel",
            aria_labelledby: ctx.trigger_id(&value),
            tabindex: "0",
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Indicator(#[props(extends = GlobalAttributes)] attributes: Vec<Attribute>) -> Element {
    let attrs = part_attrs(tb::SCOPE, tb::INDICATOR, AttrOptions::new());
    rsx! {
        div {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            ..attributes,
        }
    }
}
