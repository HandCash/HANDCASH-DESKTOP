//! Headless Combobox compound component sharing [`PopoverMachine`].
//!
//! Searchable listbox / command picker with keyboard navigation
//! (`ArrowDown`/`ArrowUp`/`Enter`/`Escape`), live query filtering,
//! `aria-activedescendant`, click-outside dismissal, and anchor positioning.

use aeon_core::{anatomy::combobox as cb, part_attrs, AttrOptions};
use aeon_primitives::{PopoverContext, PopoverEvent, PopoverMachine};
use dioxus::prelude::*;

use crate::dom::{
    attr_str, focus_element_by_id, next_uid, use_anchor_position, use_dismissable_layer,
};
use crate::hooks::{use_aeon_machine_with, use_prop_ref, AeonMachineHandle};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComboboxItemEntry {
    pub value: String,
    pub label: String,
    pub disabled: bool,
}

#[derive(Clone, Copy)]
pub struct ComboboxHandle {
    machine: AeonMachineHandle<PopoverMachine>,
    query: Signal<String>,
    selected: Signal<String>,
    highlighted: Signal<Option<String>>,
    items: Signal<Vec<ComboboxItemEntry>>,
    on_value_change: CopyValue<Option<EventHandler<String>>>,
    root_id: CopyValue<String>,
    base_id: CopyValue<String>,
}

impl ComboboxHandle {
    pub fn is_open(&self) -> bool {
        self.machine.context().open
    }

    pub fn query(&self) -> String {
        self.query.read().clone()
    }

    pub fn value(&self) -> String {
        self.selected.read().clone()
    }

    pub fn highlighted(&self) -> Option<String> {
        self.highlighted.read().clone()
    }

    pub fn root_id(&self) -> String {
        self.root_id.read().clone()
    }

    pub fn input_id(&self) -> String {
        format!("{}-input", self.base_id.read())
    }

    pub fn content_id(&self) -> String {
        format!("{}-content", self.base_id.read())
    }

    pub fn option_id(&self, value: &str) -> String {
        format!("{}-content-opt-{value}", self.base_id.read())
    }

    pub fn matches_query(&self, value: &str, label: &str) -> bool {
        let q = self.query.read().trim().to_lowercase();
        if q.is_empty() {
            return true;
        }
        value.to_lowercase().contains(&q) || label.to_lowercase().contains(&q)
    }

    pub fn visible_match_count(&self) -> usize {
        self.items
            .read()
            .iter()
            .filter(|it| self.matches_query(&it.value, &it.label))
            .count()
    }

    pub fn register_item(&self, entry: ComboboxItemEntry) {
        let mut list = self.items;
        if list
            .peek()
            .iter()
            .any(|it| it.value == entry.value && it.label == entry.label && it.disabled == entry.disabled)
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

    pub fn set_query(&self, next: String) {
        let mut q = self.query;
        q.set(next);
        if !self.is_open() {
            self.machine.send(PopoverEvent::Open);
        }
    }

    pub fn highlight(&self, value: Option<String>) {
        let mut h = self.highlighted;
        if *h.peek() != value {
            h.set(value);
        }
    }

    pub fn move_highlight(&self, delta: isize) {
        let q = self.query.peek().trim().to_lowercase();
        let enabled: Vec<String> = self
            .items
            .peek()
            .iter()
            .filter(|it| {
                !it.disabled
                    && (q.is_empty()
                        || it.value.to_lowercase().contains(&q)
                        || it.label.to_lowercase().contains(&q))
            })
            .map(|it| it.value.clone())
            .collect();
        if enabled.is_empty() {
            self.highlight(None);
            return;
        }
        let current = self.highlighted.peek().clone();
        let idx = current
            .as_deref()
            .and_then(|c| enabled.iter().position(|v| v == c));
        let next_idx = match idx {
            Some(i) => (i as isize + delta).rem_euclid(enabled.len() as isize) as usize,
            None => {
                if delta >= 0 {
                    0
                } else {
                    enabled.len() - 1
                }
            }
        };
        self.highlight(Some(enabled[next_idx].clone()));
    }

    pub fn choose(&self, value: String, label: Option<String>) {
        let resolved_label = label.unwrap_or_else(|| {
            self.items
                .peek()
                .iter()
                .find(|it| it.value == value)
                .map(|it| it.label.clone())
                .unwrap_or_else(|| value.clone())
        });
        let mut sel = self.selected;
        sel.set(value.clone());
        let mut q = self.query;
        q.set(resolved_label);
        self.highlight(None);
        self.machine.send(PopoverEvent::Close);
        if let Some(cb) = (self.on_value_change)() {
            cb.call(value);
        }
        focus_element_by_id(&self.input_id());
    }

    pub fn send(&self, event: PopoverEvent) {
        if matches!(
            event,
            PopoverEvent::Close | PopoverEvent::Escape | PopoverEvent::PointerDownOutside
        ) {
            self.highlight(None);
        }
        self.machine.send(event);
    }
}

pub fn use_combobox_context() -> ComboboxHandle {
    use_context::<ComboboxHandle>()
}

#[component]
pub fn Root(
    #[props(into, default)] default_value: String,
    #[props(into, default)] default_query: String,
    #[props(default)] default_open: bool,
    #[props(default)] on_value_change: Option<EventHandler<String>>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let machine = use_aeon_machine_with::<PopoverMachine>(PopoverContext { open: default_open });
    let query = use_signal(|| default_query);
    let selected = use_signal(|| default_value);
    let highlighted = use_signal(|| None::<String>);
    let items = use_signal(Vec::<ComboboxItemEntry>::new);
    let on_change_ref = use_prop_ref(on_value_change);

    let user_id = attr_str(&attributes, "id");
    let base_id = use_hook(|| CopyValue::new(next_uid("combobox")));
    let root_id_val = user_id
        .clone()
        .unwrap_or_else(|| format!("{}-root", base_id.read()));
    let root_id = use_hook(|| CopyValue::new(root_id_val.clone()));

    let ctx = use_context_provider(|| ComboboxHandle {
        machine,
        query,
        selected,
        highlighted,
        items,
        on_value_change: on_change_ref,
        root_id,
        base_id,
    });

    let open = ctx.is_open();
    let iid = ctx.input_id();
    use_dismissable_layer(
        ctx.root_id(),
        open,
        Callback::new(move |_| ctx.send(PopoverEvent::PointerDownOutside)),
        Callback::new(move |_| {
            ctx.send(PopoverEvent::Escape);
            focus_element_by_id(&iid);
        }),
    );

    let attrs = part_attrs(
        cb::SCOPE,
        cb::ROOT,
        AttrOptions::new().state(if open { "open" } else { "closed" }),
    );
    let generated_id = user_id.is_none().then_some(root_id_val);

    rsx! {
        div {
            id: generated_id,
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Input(
    #[props(into, default)] placeholder: Option<String>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
) -> Element {
    let ctx = use_combobox_context();
    let open = ctx.is_open();
    let active_desc = open
        .then(|| ctx.highlighted().map(|v| ctx.option_id(&v)))
        .flatten();
    let attrs = part_attrs(
        cb::SCOPE,
        cb::INPUT,
        AttrOptions::new().state(if open { "open" } else { "closed" }),
    );

    rsx! {
        input {
            id: ctx.input_id(),
            r#type: "text",
            role: "combobox",
            autocomplete: "off",
            aria_expanded: if open { "true" } else { "false" },
            aria_autocomplete: "list",
            aria_controls: open.then(|| ctx.content_id()),
            aria_activedescendant: active_desc,
            placeholder: placeholder,
            value: ctx.query(),
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            onfocus: move |_| ctx.send(PopoverEvent::Open),
            oninput: move |evt: FormEvent| ctx.set_query(evt.value()),
            onkeydown: move |evt: KeyboardEvent| match evt.key() {
                Key::ArrowDown => {
                    evt.prevent_default();
                    if !ctx.is_open() {
                        ctx.send(PopoverEvent::Open);
                    }
                    ctx.move_highlight(1);
                }
                Key::ArrowUp => {
                    evt.prevent_default();
                    if !ctx.is_open() {
                        ctx.send(PopoverEvent::Open);
                    }
                    ctx.move_highlight(-1);
                }
                Key::Enter if ctx.is_open() => {
                    evt.prevent_default();
                    if let Some(pick) = ctx.highlighted() {
                        ctx.choose(pick, None);
                    }
                }
                Key::Escape if ctx.is_open() => {
                    evt.prevent_default();
                    ctx.send(PopoverEvent::Escape);
                }
                _ => {}
            },
            ..attributes,
        }
    }
}

#[component]
pub fn Icon(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    #[props(default)] children: Option<Element>,
) -> Element {
    let attrs = part_attrs(cb::SCOPE, cb::ICON, AttrOptions::new());
    rsx! {
        span {
            aria_hidden: "true",
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            ..attributes,
            if let Some(children) = children {
                {children}
            } else {
                svg {
                    width: "14",
                    height: "14",
                    view_box: "0 0 16 16",
                    fill: "none",
                    path {
                        d: "M7 12a5 5 0 1 1 0-10 5 5 0 0 1 0 10Zm7 2-3.2-3.2",
                        stroke: "currentColor",
                        stroke_width: "1.6",
                        stroke_linecap: "round",
                    }
                }
            }
        }
    }
}

#[component]
pub fn Content(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = use_combobox_context();
    let open = ctx.is_open();
    let content_id = ctx.content_id();

    use_anchor_position(ctx.input_id(), content_id.clone(), open, true);

    if !open {
        return rsx! {};
    }
    let attrs = part_attrs(cb::SCOPE, cb::CONTENT, AttrOptions::new().state("open"));
    rsx! {
        div {
            id: content_id,
            role: "listbox",
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Item(
    #[props(into)] value: String,
    #[props(into, default)] label: Option<String>,
    #[props(default)] disabled: bool,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = use_combobox_context();
    let resolved_label = label.clone().unwrap_or_else(|| value.clone());
    let reg_val = value.clone();
    let reg_lbl = resolved_label.clone();
    use_effect(use_reactive(
        (&reg_val, &reg_lbl, &disabled),
        move |(value, label, disabled)| {
            ctx.register_item(ComboboxItemEntry {
                value,
                label,
                disabled,
            });
        },
    ));

    if !ctx.matches_query(&value, &resolved_label) {
        return rsx! {};
    }

    let selected = ctx.value() == value;
    let highlighted = ctx.highlighted().as_deref() == Some(value.as_str());
    let state = if selected {
        "selected"
    } else if highlighted {
        "highlighted"
    } else {
        "unselected"
    };
    let attrs = part_attrs(
        cb::SCOPE,
        cb::ITEM,
        AttrOptions::new()
            .state(state)
            .disabled(disabled)
            .highlighted(highlighted || selected),
    );
    let hover_val = value.clone();

    rsx! {
        button {
            id: ctx.option_id(&value),
            r#type: "button",
            role: "option",
            aria_selected: if selected { "true" } else { "false" },
            disabled: disabled,
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            "data-disabled": attrs.disabled,
            "data-highlighted": attrs.highlighted,
            onpointerenter: move |_| {
                if !disabled {
                    ctx.highlight(Some(hover_val.clone()));
                }
            },
            onclick: move |_| {
                if !disabled {
                    ctx.choose(value.clone(), Some(resolved_label.clone()));
                }
            },
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Empty(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = use_combobox_context();
    if ctx.visible_match_count() > 0 {
        return rsx! {};
    }
    let attrs = part_attrs(cb::SCOPE, cb::EMPTY, AttrOptions::new());
    rsx! {
        div {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            ..attributes,
            {children}
        }
    }
}
