//! Headless Accordion compound component driven by [`AccordionMachine`].
//!
//! Includes `aria-controls` / `aria-labelledby` linkage and `ArrowDown`/`ArrowUp`/`Home`/`End`
//! keyboard navigation across item triggers.

use aeon_core::{anatomy::accordion as acc, part_attrs, AttrOptions};
use aeon_primitives::{AccordionContext, AccordionEvent, AccordionMachine};
use dioxus::prelude::*;

use crate::dom::{focus_element_by_id, next_uid};
use crate::hooks::{use_aeon_machine_with, use_prop_ref, use_synced_prop, AeonMachineHandle};

#[derive(Debug, Clone, PartialEq, Eq)]
struct AccordionItemEntry {
    value: String,
    disabled: bool,
}

#[derive(Clone, Copy)]
pub struct AccordionHandle {
    machine: AeonMachineHandle<AccordionMachine>,
    controlled_value: Signal<Option<Vec<String>>>,
    on_value_change: CopyValue<Option<EventHandler<Vec<String>>>>,
    items: Signal<Vec<AccordionItemEntry>>,
    base_id: CopyValue<String>,
}

impl AccordionHandle {
    pub fn open_values(&self) -> Vec<String> {
        self.controlled_value
            .read()
            .clone()
            .unwrap_or_else(|| self.machine.context().value)
    }

    pub fn is_open(&self, item: &str) -> bool {
        self.open_values().iter().any(|v| v == item)
    }

    pub fn trigger_id(&self, item: &str) -> String {
        format!("{}-trigger-{item}", self.base_id.read())
    }

    pub fn content_id(&self, item: &str) -> String {
        format!("{}-content-{item}", self.base_id.read())
    }

    fn register_item(&self, entry: AccordionItemEntry) {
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

    pub fn toggle(&self, item: impl Into<String>) {
        let item = item.into();
        self.machine.send(AccordionEvent::Toggle(item));
        let next = self.machine.peek_snapshot().context.value;
        if let Some(cb) = (self.on_value_change)() {
            cb.call(next);
        }
    }

    pub fn move_focus(&self, current: &str, delta: isize) {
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
        focus_element_by_id(&self.trigger_id(&enabled[next_idx]));
    }

    pub fn focus_edge(&self, first: bool) {
        let enabled: Vec<String> = self
            .items
            .peek()
            .iter()
            .filter(|it| !it.disabled)
            .map(|it| it.value.clone())
            .collect();
        let target = if first { enabled.first() } else { enabled.last() };
        if let Some(val) = target {
            focus_element_by_id(&self.trigger_id(val));
        }
    }
}

#[derive(Clone)]
struct AccordionItemCtx {
    value: String,
    disabled: bool,
}

pub fn use_accordion_context() -> AccordionHandle {
    use_context::<AccordionHandle>()
}

#[component]
pub fn Root(
    #[props(default)] value: Option<Vec<String>>,
    #[props(default)] default_value: Vec<String>,
    #[props(default)] multiple: bool,
    #[props(default = true)] collapsible: bool,
    #[props(default)] on_value_change: Option<EventHandler<Vec<String>>>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let initial = value.clone().unwrap_or(default_value);
    let machine = use_aeon_machine_with::<AccordionMachine>(AccordionContext {
        value: initial,
        multiple,
        collapsible,
    });
    let controlled_sig = use_synced_prop(value.clone());
    let on_change_ref = use_prop_ref(on_value_change);
    let items = use_signal(Vec::<AccordionItemEntry>::new);
    let base_id = use_hook(|| CopyValue::new(next_uid("accordion")));

    use_effect(use_reactive((&value,), move |(value,)| {
        if let Some(v) = value {
            if machine.peek_snapshot().context.value != v {
                machine.send(AccordionEvent::SetValue(v));
            }
        }
    }));

    use_context_provider(|| AccordionHandle {
        machine,
        controlled_value: controlled_sig,
        on_value_change: on_change_ref,
        items,
        base_id,
    });

    let attrs = part_attrs(acc::SCOPE, acc::ROOT, AttrOptions::new());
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
pub fn Item(
    #[props(into)] value: String,
    #[props(default)] disabled: bool,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = use_accordion_context();
    let reg_val = value.clone();
    use_effect(use_reactive((&reg_val, &disabled), move |(value, disabled)| {
        ctx.register_item(AccordionItemEntry { value, disabled });
    }));

    let open = ctx.is_open(&value);
    use_context_provider(|| AccordionItemCtx {
        value: value.clone(),
        disabled,
    });
    let attrs = part_attrs(
        acc::SCOPE,
        acc::ITEM,
        AttrOptions::new()
            .state(if open { "open" } else { "closed" })
            .disabled(disabled),
    );

    rsx! {
        div {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            "data-disabled": attrs.disabled,
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn ItemTrigger(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let acc_ctx = use_accordion_context();
    let item = use_context::<AccordionItemCtx>();
    let open = acc_ctx.is_open(&item.value);
    let trigger_id = acc_ctx.trigger_id(&item.value);
    let content_id = acc_ctx.content_id(&item.value);
    let attrs = part_attrs(
        acc::SCOPE,
        acc::ITEM_TRIGGER,
        AttrOptions::new()
            .state(if open { "open" } else { "closed" })
            .disabled(item.disabled),
    );
    let click_val = item.value.clone();
    let key_val = item.value.clone();
    let disabled = item.disabled;

    rsx! {
        button {
            id: trigger_id,
            r#type: "button",
            aria_expanded: if open { "true" } else { "false" },
            aria_controls: content_id,
            disabled: disabled,
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            "data-disabled": attrs.disabled,
            onclick: move |_| {
                if !disabled {
                    acc_ctx.toggle(click_val.clone());
                }
            },
            onkeydown: move |evt: KeyboardEvent| match evt.key() {
                Key::ArrowDown => {
                    evt.prevent_default();
                    acc_ctx.move_focus(&key_val, 1);
                }
                Key::ArrowUp => {
                    evt.prevent_default();
                    acc_ctx.move_focus(&key_val, -1);
                }
                Key::Home => {
                    evt.prevent_default();
                    acc_ctx.focus_edge(true);
                }
                Key::End => {
                    evt.prevent_default();
                    acc_ctx.focus_edge(false);
                }
                _ => {}
            },
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn ItemIndicator(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    #[props(default)] children: Option<Element>,
) -> Element {
    let acc_ctx = use_accordion_context();
    let item = use_context::<AccordionItemCtx>();
    let open = acc_ctx.is_open(&item.value);
    let attrs = part_attrs(
        acc::SCOPE,
        acc::ITEM_INDICATOR,
        AttrOptions::new().state(if open { "open" } else { "closed" }),
    );

    rsx! {
        span {
            aria_hidden: "true",
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            ..attributes,
            if let Some(children) = children {
                {children}
            } else if open {
                "−"
            } else {
                "+"
            }
        }
    }
}

#[component]
pub fn ItemContent(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let acc_ctx = use_accordion_context();
    let item = use_context::<AccordionItemCtx>();
    if !acc_ctx.is_open(&item.value) {
        return rsx! {};
    }
    let attrs = part_attrs(acc::SCOPE, acc::ITEM_CONTENT, AttrOptions::new().state("open"));

    rsx! {
        div {
            id: acc_ctx.content_id(&item.value),
            role: "region",
            aria_labelledby: acc_ctx.trigger_id(&item.value),
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            ..attributes,
            {children}
        }
    }
}
