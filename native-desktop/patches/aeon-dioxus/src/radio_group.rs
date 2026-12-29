//! Headless RadioGroup compound component driven by [`TabsMachine`].
//!
//! Includes roving `tabindex` and `ArrowUp`/`ArrowDown`/`ArrowLeft`/`ArrowRight` selection.

use aeon_core::{anatomy::radio_group as rg, part_attrs, AttrOptions};
use aeon_primitives::{TabsContext, TabsEvent, TabsMachine};
use dioxus::prelude::*;

use crate::dom::{focus_element_by_id, next_uid};
use crate::hooks::{use_aeon_machine_with, use_prop_ref, use_synced_prop, AeonMachineHandle};

#[derive(Debug, Clone, PartialEq, Eq)]
struct RadioItemEntry {
    value: String,
    disabled: bool,
}

#[derive(Clone, Copy)]
pub struct RadioGroupHandle {
    machine: AeonMachineHandle<TabsMachine>,
    controlled_value: Signal<Option<String>>,
    on_value_change: CopyValue<Option<EventHandler<String>>>,
    items: Signal<Vec<RadioItemEntry>>,
    base_id: CopyValue<String>,
}

impl RadioGroupHandle {
    pub fn value(&self) -> String {
        self.controlled_value
            .read()
            .clone()
            .unwrap_or_else(|| self.machine.context().value)
    }

    pub fn control_id(&self, value: &str) -> String {
        format!("{}-radio-{value}", self.base_id.read())
    }

    fn register_item(&self, entry: RadioItemEntry) {
        let mut list = self.items;
        if list
            .peek()
            .iter()
            .any(|it| it.value == entry.value && it.disabled == entry.disabled)
        {
            return;
        }
        list.with_mut(|vec| {
            if let Some(slot) = vec.iter_mut().find(|it| it.value == entry.value) {
                *slot = entry;
            } else {
                vec.push(entry);
            }
        });
    }

    pub fn is_tab_stop(&self, value: &str, disabled: bool) -> bool {
        if disabled {
            return false;
        }
        let cur = self.value();
        if !cur.is_empty() {
            return cur == value;
        }
        self.items
            .read()
            .iter()
            .find(|it| !it.disabled)
            .map(|it| it.value == value)
            .unwrap_or(true)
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

    pub fn move_selection(&self, current: &str, delta: isize) {
        let enabled: Vec<String> = self
            .items
            .peek()
            .iter()
            .filter(|it| !it.disabled)
            .map(|it| it.value.clone())
            .collect();
        if enabled.is_empty() {
            return;
        }
        let idx = enabled.iter().position(|v| v == current).unwrap_or(0);
        let next_idx = (idx as isize + delta).rem_euclid(enabled.len() as isize) as usize;
        let next_val = enabled[next_idx].clone();
        self.select(next_val.clone());
        focus_element_by_id(&self.control_id(&next_val));
    }
}

#[derive(Clone)]
struct RadioItemCtx {
    value: String,
    disabled: bool,
}

pub fn use_radio_group_context() -> RadioGroupHandle {
    use_context::<RadioGroupHandle>()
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
    let items = use_signal(Vec::<RadioItemEntry>::new);
    let base_id = use_hook(|| CopyValue::new(next_uid("radio")));

    use_effect(use_reactive((&value,), move |(value,)| {
        if let Some(v) = value {
            if machine.peek_snapshot().context.value != v {
                machine.send(TabsEvent::SetValue(v));
            }
        }
    }));

    use_context_provider(|| RadioGroupHandle {
        machine,
        controlled_value: controlled_sig,
        on_value_change: on_change_ref,
        items,
        base_id,
    });
    let attrs = part_attrs(rg::SCOPE, rg::ROOT, AttrOptions::new());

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
    let ctx = use_radio_group_context();
    let reg_val = value.clone();
    use_effect(use_reactive((&reg_val, &disabled), move |(value, disabled)| {
        ctx.register_item(RadioItemEntry { value, disabled });
    }));

    let checked = ctx.value() == value;
    use_context_provider(|| RadioItemCtx {
        value: value.clone(),
        disabled,
    });
    let attrs = part_attrs(
        rg::SCOPE,
        rg::ITEM,
        AttrOptions::new()
            .state(if checked { "checked" } else { "unchecked" })
            .disabled(disabled),
    );

    rsx! {
        label {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            "data-disabled": attrs.disabled,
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
pub fn ItemControl(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    #[props(default)] children: Option<Element>,
) -> Element {
    let group = use_radio_group_context();
    let item = use_context::<RadioItemCtx>();
    let checked = group.value() == item.value;
    let disabled = item.disabled;
    let tab_stop = group.is_tab_stop(&item.value, disabled);
    let val = item.value.clone();
    let attrs = part_attrs(
        rg::SCOPE,
        rg::ITEM_CONTROL,
        AttrOptions::new()
            .state(if checked { "checked" } else { "unchecked" })
            .disabled(disabled),
    );

    rsx! {
        span {
            id: group.control_id(&item.value),
            role: "radio",
            aria_checked: if checked { "true" } else { "false" },
            tabindex: if tab_stop { "0" } else { "-1" },
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            "data-disabled": attrs.disabled,
            onkeydown: move |evt: KeyboardEvent| {
                if disabled {
                    return;
                }
                match evt.key() {
                    Key::ArrowDown | Key::ArrowRight => {
                        evt.prevent_default();
                        group.move_selection(&val, 1);
                    }
                    Key::ArrowUp | Key::ArrowLeft => {
                        evt.prevent_default();
                        group.move_selection(&val, -1);
                    }
                    Key::Enter => {
                        evt.prevent_default();
                        group.select(val.clone());
                    }
                    Key::Character(ref s) if s == " " => {
                        evt.prevent_default();
                        group.select(val.clone());
                    }
                    _ => {}
                }
            },
            ..attributes,
            if let Some(children) = children {
                {children}
            } else {
                ItemIndicator {}
            }
        }
    }
}

#[component]
pub fn ItemIndicator(#[props(extends = GlobalAttributes)] attributes: Vec<Attribute>) -> Element {
    let group = use_radio_group_context();
    let item = use_context::<RadioItemCtx>();
    let checked = group.value() == item.value;
    let attrs = part_attrs(
        rg::SCOPE,
        rg::ITEM_INDICATOR,
        AttrOptions::new().state(if checked { "checked" } else { "unchecked" }),
    );

    rsx! {
        span {
            aria_hidden: "true",
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            ..attributes,
        }
    }
}

#[component]
pub fn ItemLabel(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let attrs = part_attrs(rg::SCOPE, rg::ITEM_LABEL, AttrOptions::new());
    rsx! {
        span {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            ..attributes,
            {children}
        }
    }
}
