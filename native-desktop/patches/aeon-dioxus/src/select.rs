//! Headless Select compound component sharing [`PopoverMachine`].
//!
//! Features full keyboard listbox navigation (`ArrowDown`/`ArrowUp`/`Home`/`End`/`Enter`/`Space`/`Escape`),
//! `aria-activedescendant` + `aria-controls`, initial label resolution via registered items,
//! click-outside dismissal, and width-matched anchor positioning.

use aeon_core::{anatomy::select as sel, part_attrs, AttrOptions};
use aeon_primitives::{PopoverContext, PopoverEvent, PopoverMachine};
use dioxus::prelude::*;

use crate::dom::{
    attr_str, focus_element_by_id, next_uid, use_anchor_position, use_dismissable_layer,
};
use crate::hooks::{use_aeon_machine_with, use_prop_ref, use_synced_prop, AeonMachineHandle};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectItemEntry {
    pub value: String,
    pub label: Option<String>,
    pub disabled: bool,
}

#[derive(Clone, Copy)]
pub struct SelectHandle {
    machine: AeonMachineHandle<PopoverMachine>,
    controlled_value: Signal<Option<String>>,
    selected: Signal<String>,
    selected_label: Signal<Option<String>>,
    highlighted: Signal<Option<String>>,
    items: Signal<Vec<SelectItemEntry>>,
    on_value_change: CopyValue<Option<EventHandler<String>>>,
    root_id: CopyValue<String>,
    base_id: CopyValue<String>,
}

impl SelectHandle {
    pub fn is_open(&self) -> bool {
        self.machine.context().open
    }

    pub fn value(&self) -> String {
        self.controlled_value
            .read()
            .clone()
            .unwrap_or_else(|| self.selected.read().clone())
    }

    /// Resolve the human-readable label for the current value from registered items
    /// or the last clicked item.
    pub fn label(&self) -> Option<String> {
        let cur = self.value();
        if let Some(entry) = self.items.read().iter().find(|it| it.value == cur) {
            if let Some(ref lbl) = entry.label {
                return Some(lbl.clone());
            }
        }
        self.selected_label.read().clone()
    }

    pub fn highlighted(&self) -> Option<String> {
        self.highlighted.read().clone()
    }

    pub fn option_id(&self, value: &str) -> String {
        format!("{}-listbox-opt-{}", self.base_id.read(), value)
    }

    pub fn root_id(&self) -> String {
        self.root_id.read().clone()
    }

    pub fn trigger_id(&self) -> String {
        format!("{}-trigger", self.base_id.read())
    }

    pub fn positioner_id(&self) -> String {
        format!("{}-pos", self.base_id.read())
    }

    pub fn listbox_id(&self) -> String {
        format!("{}-listbox", self.base_id.read())
    }

    pub fn register_item(&self, entry: SelectItemEntry) {
        let mut list = self.items;
        let exists_same = list
            .peek()
            .iter()
            .any(|it| it.value == entry.value && it.label == entry.label && it.disabled == entry.disabled);
        if exists_same {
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

    pub fn highlight(&self, value: Option<String>) {
        let mut h = self.highlighted;
        if *h.peek() != value {
            h.set(value);
        }
    }

    pub fn move_highlight(&self, delta: isize) {
        let enabled: Vec<String> = self
            .items
            .peek()
            .iter()
            .filter(|it| !it.disabled)
            .map(|it| it.value.clone())
            .collect();
        if enabled.is_empty() {
            self.highlight(None);
            return;
        }
        let current = self.highlighted.peek().clone().or_else(|| {
            let v = self.value();
            (!v.is_empty()).then_some(v)
        });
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

    pub fn highlight_edge(&self, first: bool) {
        let enabled: Vec<String> = self
            .items
            .peek()
            .iter()
            .filter(|it| !it.disabled)
            .map(|it| it.value.clone())
            .collect();
        let target = if first {
            enabled.first().cloned()
        } else {
            enabled.last().cloned()
        };
        self.highlight(target);
    }

    pub fn choose(&self, value: String, label: Option<String>) {
        if self.controlled_value.peek().is_none() {
            let mut s = self.selected;
            s.set(value.clone());
        }
        let resolved_label = label.or_else(|| {
            self.items
                .peek()
                .iter()
                .find(|it| it.value == value)
                .and_then(|it| it.label.clone())
        });
        let mut l = self.selected_label;
        l.set(resolved_label);
        self.highlight(None);
        self.machine.send(PopoverEvent::Close);
        if let Some(cb) = (self.on_value_change)() {
            cb.call(value);
        }
        focus_element_by_id(&self.trigger_id());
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

    pub fn handle_keydown(&self, evt: KeyboardEvent) {
        let open = self.is_open();
        match evt.key() {
            Key::ArrowDown => {
                evt.prevent_default();
                if !open {
                    self.send(PopoverEvent::Open);
                    let cur = self.value();
                    if !cur.is_empty() {
                        self.highlight(Some(cur));
                    } else {
                        self.highlight_edge(true);
                    }
                } else {
                    self.move_highlight(1);
                }
            }
            Key::ArrowUp => {
                evt.prevent_default();
                if !open {
                    self.send(PopoverEvent::Open);
                    self.highlight_edge(false);
                } else {
                    self.move_highlight(-1);
                }
            }
            Key::Home if open => {
                evt.prevent_default();
                self.highlight_edge(true);
            }
            Key::End if open => {
                evt.prevent_default();
                self.highlight_edge(false);
            }
            Key::Enter => {
                evt.prevent_default();
                if !open {
                    self.send(PopoverEvent::Open);
                } else if let Some(pick) = self.highlighted().or_else(|| {
                    self.items
                        .peek()
                        .iter()
                        .find(|it| !it.disabled)
                        .map(|it| it.value.clone())
                }) {
                    self.choose(pick, None);
                }
            }
            Key::Character(ref s) if s == " " => {
                evt.prevent_default();
                if !open {
                    self.send(PopoverEvent::Open);
                } else if let Some(pick) = self.highlighted() {
                    self.choose(pick, None);
                }
            }
            Key::Escape if open => {
                evt.prevent_default();
                self.send(PopoverEvent::Escape);
                focus_element_by_id(&self.trigger_id());
            }
            _ => {}
        }
    }
}

pub fn use_select_context() -> SelectHandle {
    use_context::<SelectHandle>()
}

#[component]
pub fn Root(
    #[props(into, default)] value: Option<String>,
    #[props(into, default)] default_value: String,
    #[props(default)] default_open: bool,
    #[props(default)] on_value_change: Option<EventHandler<String>>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let machine = use_aeon_machine_with::<PopoverMachine>(PopoverContext { open: default_open });
    let controlled_sig = use_synced_prop(value.clone());
    let mut selected = use_signal(|| value.clone().unwrap_or(default_value));
    let selected_label = use_signal(|| None::<String>);
    let highlighted = use_signal(|| None::<String>);
    let items = use_signal(Vec::<SelectItemEntry>::new);
    let on_change_ref = use_prop_ref(on_value_change);

    use_effect(use_reactive((&value,), move |(value,)| {
        if let Some(v) = value {
            if *selected.peek() != v {
                selected.set(v);
            }
        }
    }));

    let user_id = attr_str(&attributes, "id");
    let base_id = use_hook(|| CopyValue::new(next_uid("select")));
    let root_id_val = user_id
        .clone()
        .unwrap_or_else(|| format!("{}-root", base_id.read()));
    let root_id = use_hook(|| CopyValue::new(root_id_val.clone()));

    let ctx = use_context_provider(|| SelectHandle {
        machine,
        controlled_value: controlled_sig,
        selected,
        selected_label,
        highlighted,
        items,
        on_value_change: on_change_ref,
        root_id,
        base_id,
    });

    let open = ctx.is_open();
    let tid = ctx.trigger_id();
    use_dismissable_layer(
        ctx.root_id(),
        open,
        Callback::new(move |_| ctx.send(PopoverEvent::PointerDownOutside)),
        Callback::new(move |_| {
            ctx.send(PopoverEvent::Escape);
            focus_element_by_id(&tid);
        }),
    );

    let attrs = part_attrs(
        sel::SCOPE,
        sel::ROOT,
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
pub fn Trigger(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = use_select_context();
    let open = ctx.is_open();
    let active_desc = open
        .then(|| ctx.highlighted().map(|v| ctx.option_id(&v)))
        .flatten();
    let attrs = part_attrs(
        sel::SCOPE,
        sel::TRIGGER,
        AttrOptions::new().state(if open { "open" } else { "closed" }),
    );

    rsx! {
        button {
            id: ctx.trigger_id(),
            r#type: "button",
            role: "combobox",
            aria_expanded: if open { "true" } else { "false" },
            aria_haspopup: "listbox",
            aria_controls: open.then(|| ctx.listbox_id()),
            aria_activedescendant: active_desc,
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            onclick: move |_| ctx.send(PopoverEvent::Toggle),
            onkeydown: move |evt: KeyboardEvent| ctx.handle_keydown(evt),
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Value(
    #[props(into, default)] placeholder: Option<String>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
) -> Element {
    let ctx = use_select_context();
    let val = ctx.value();
    let display = if val.is_empty() {
        placeholder.unwrap_or_else(|| "Select…".to_string())
    } else {
        ctx.label().unwrap_or(val)
    };
    let attrs = part_attrs(sel::SCOPE, sel::VALUE, AttrOptions::new());

    rsx! {
        span {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            ..attributes,
            "{display}"
        }
    }
}

#[component]
pub fn Icon(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    #[props(default)] children: Option<Element>,
) -> Element {
    let attrs = part_attrs(sel::SCOPE, sel::ICON, AttrOptions::new());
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
                        d: "M4 6l4 4 4-4",
                        stroke: "currentColor",
                        stroke_width: "1.6",
                        stroke_linecap: "round",
                        stroke_linejoin: "round",
                    }
                }
            }
        }
    }
}

#[component]
pub fn Backdrop(#[props(extends = GlobalAttributes)] attributes: Vec<Attribute>) -> Element {
    let ctx = use_select_context();
    if !ctx.is_open() {
        return rsx! {};
    }
    let attrs = part_attrs(sel::SCOPE, sel::BACKDROP, AttrOptions::new().state("open"));
    rsx! {
        div {
            aria_hidden: "true",
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            onclick: move |_| ctx.send(PopoverEvent::PointerDownOutside),
            ..attributes,
        }
    }
}

#[component]
pub fn Positioner(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = use_select_context();
    let open = ctx.is_open();
    let pos_id = ctx.positioner_id();

    use_anchor_position(ctx.trigger_id(), pos_id.clone(), open, true);

    if !open {
        return rsx! {};
    }
    let attrs = part_attrs(sel::SCOPE, sel::POSITIONER, AttrOptions::new().state("open"));
    rsx! {
        div {
            id: pos_id,
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Content(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = use_select_context();
    if !ctx.is_open() {
        return rsx! {};
    }
    let active_desc = ctx.highlighted().map(|v| ctx.option_id(&v));
    let attrs = part_attrs(sel::SCOPE, sel::CONTENT, AttrOptions::new().state("open"));
    rsx! {
        div {
            id: ctx.listbox_id(),
            role: "listbox",
            tabindex: "-1",
            aria_activedescendant: active_desc,
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            onkeydown: move |evt: KeyboardEvent| ctx.handle_keydown(evt),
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
    let attrs = part_attrs(sel::SCOPE, sel::GROUP, AttrOptions::new());
    rsx! {
        div {
            role: "presentation",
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
    #[props(into, default)] label: Option<String>,
    #[props(default)] disabled: bool,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = use_select_context();
    let reg_val = value.clone();
    let reg_lbl = label.clone();
    use_effect(use_reactive(
        (&reg_val, &reg_lbl, &disabled),
        move |(value, label, disabled)| {
            ctx.register_item(SelectItemEntry {
                value,
                label,
                disabled,
            });
        },
    ));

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
        sel::SCOPE,
        sel::ITEM,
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
                    ctx.choose(value.clone(), label.clone());
                }
            },
            ..attributes,
            {children}
        }
    }
}
