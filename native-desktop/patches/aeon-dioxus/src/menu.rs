//! Headless Menu compound component driven by [`PopoverMachine`].
//!
//! Includes outside-click & Escape dismissal, viewport-clamped anchor positioning,
//! and `ArrowDown`/`ArrowUp`/`Home`/`End` roving keyboard navigation.

use aeon_core::{anatomy::menu as mn, part_attrs, AttrOptions};
use aeon_primitives::{PopoverContext, PopoverEvent, PopoverMachine};
use dioxus::prelude::*;

use crate::dom::{
    attr_str, focus_element_by_id, next_uid, use_anchor_position, use_dismissable_layer,
};
use crate::hooks::{use_aeon_machine_with, use_prop_ref, AeonMachineHandle};

#[derive(Debug, Clone, PartialEq, Eq)]
struct MenuItemEntry {
    value: String,
    dom_id: String,
    disabled: bool,
}

#[derive(Clone, Copy)]
pub struct MenuHandle {
    machine: AeonMachineHandle<PopoverMachine>,
    on_select: CopyValue<Option<EventHandler<String>>>,
    items: Signal<Vec<MenuItemEntry>>,
    active_index: Signal<Option<usize>>,
    root_id: CopyValue<String>,
    base_id: CopyValue<String>,
}

impl MenuHandle {
    pub fn is_open(&self) -> bool {
        self.machine.context().open
    }

    pub fn send(&self, event: PopoverEvent) {
        if matches!(
            event,
            PopoverEvent::Close | PopoverEvent::Escape | PopoverEvent::PointerDownOutside
        ) {
            let mut idx = self.active_index;
            idx.set(None);
        }
        self.machine.send(event);
    }

    pub fn select(&self, value: String) {
        if let Some(cb) = (self.on_select)() {
            cb.call(value);
        }
        self.send(PopoverEvent::Close);
        focus_element_by_id(&self.trigger_id());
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

    pub fn content_id(&self) -> String {
        format!("{}-content", self.base_id.read())
    }

    pub fn item_dom_id(&self, value: &str) -> String {
        format!("{}-content-item-{value}", self.base_id.read())
    }

    fn register_item(&self, entry: MenuItemEntry) {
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

    fn focus_move(&self, delta: isize) {
        let enabled: Vec<(usize, String)> = self
            .items
            .peek()
            .iter()
            .enumerate()
            .filter(|(_, it)| !it.disabled)
            .map(|(i, it)| (i, it.dom_id.clone()))
            .collect();
        if enabled.is_empty() {
            return;
        }
        let cur = *self.active_index.peek();
        let pos = cur.and_then(|c| enabled.iter().position(|(i, _)| *i == c));
        let next = match pos {
            Some(p) => (p as isize + delta).rem_euclid(enabled.len() as isize) as usize,
            None => {
                if delta >= 0 {
                    0
                } else {
                    enabled.len() - 1
                }
            }
        };
        let (target_idx, dom_id) = &enabled[next];
        let mut idx = self.active_index;
        idx.set(Some(*target_idx));
        focus_element_by_id(dom_id);
    }

    fn focus_edge(&self, first: bool) {
        let enabled: Vec<(usize, String)> = self
            .items
            .peek()
            .iter()
            .enumerate()
            .filter(|(_, it)| !it.disabled)
            .map(|(i, it)| (i, it.dom_id.clone()))
            .collect();
        let target = if first {
            enabled.first()
        } else {
            enabled.last()
        };
        if let Some((target_idx, dom_id)) = target {
            let mut idx = self.active_index;
            idx.set(Some(*target_idx));
            focus_element_by_id(dom_id);
        }
    }
}

pub fn use_menu_context() -> MenuHandle {
    use_context::<MenuHandle>()
}

#[component]
pub fn Root(
    #[props(default)] default_open: bool,
    #[props(default)] on_select: Option<EventHandler<String>>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let machine = use_aeon_machine_with::<PopoverMachine>(PopoverContext { open: default_open });
    let on_select_ref = use_prop_ref(on_select);
    let items = use_signal(Vec::<MenuItemEntry>::new);
    let active_index = use_signal(|| None::<usize>);

    let user_id = attr_str(&attributes, "id");
    let base_id = use_hook(|| CopyValue::new(next_uid("menu")));
    let root_id_val = user_id
        .clone()
        .unwrap_or_else(|| format!("{}-root", base_id.read()));
    let root_id = use_hook(|| CopyValue::new(root_id_val.clone()));

    let ctx = use_context_provider(|| MenuHandle {
        machine,
        on_select: on_select_ref,
        items,
        active_index,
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
        mn::SCOPE,
        mn::ROOT,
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
    let ctx = use_menu_context();
    let open = ctx.is_open();
    let attrs = part_attrs(
        mn::SCOPE,
        mn::TRIGGER,
        AttrOptions::new().state(if open { "open" } else { "closed" }),
    );

    rsx! {
        button {
            id: ctx.trigger_id(),
            r#type: "button",
            aria_haspopup: "menu",
            aria_expanded: if open { "true" } else { "false" },
            aria_controls: open.then(|| ctx.content_id()),
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            onclick: move |_| ctx.send(PopoverEvent::Toggle),
            onkeydown: move |evt: KeyboardEvent| match evt.key() {
                Key::ArrowDown => {
                    evt.prevent_default();
                    if !ctx.is_open() {
                        ctx.send(PopoverEvent::Open);
                    }
                    ctx.focus_edge(true);
                }
                Key::ArrowUp => {
                    evt.prevent_default();
                    if !ctx.is_open() {
                        ctx.send(PopoverEvent::Open);
                    }
                    ctx.focus_edge(false);
                }
                Key::Escape if ctx.is_open() => {
                    evt.prevent_default();
                    ctx.send(PopoverEvent::Escape);
                }
                _ => {}
            },
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Positioner(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = use_menu_context();
    let open = ctx.is_open();
    let pos_id = ctx.positioner_id();

    use_anchor_position(ctx.trigger_id(), pos_id.clone(), open, false);

    if !open {
        return rsx! {};
    }
    let attrs = part_attrs(mn::SCOPE, mn::POSITIONER, AttrOptions::new().state("open"));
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
    let ctx = use_menu_context();
    if !ctx.is_open() {
        return rsx! {};
    }
    let attrs = part_attrs(mn::SCOPE, mn::CONTENT, AttrOptions::new().state("open"));
    let tid = ctx.trigger_id();
    rsx! {
        div {
            id: ctx.content_id(),
            role: "menu",
            tabindex: "-1",
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            onkeydown: move |evt: KeyboardEvent| match evt.key() {
                Key::ArrowDown => {
                    evt.prevent_default();
                    ctx.focus_move(1);
                }
                Key::ArrowUp => {
                    evt.prevent_default();
                    ctx.focus_move(-1);
                }
                Key::Home => {
                    evt.prevent_default();
                    ctx.focus_edge(true);
                }
                Key::End => {
                    evt.prevent_default();
                    ctx.focus_edge(false);
                }
                Key::Escape => {
                    evt.prevent_default();
                    ctx.send(PopoverEvent::Escape);
                    focus_element_by_id(&tid);
                }
                _ => {}
            },
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Item(
    #[props(into)] value: String,
    #[props(default)] disabled: bool,
    #[props(default)] onclick: Option<EventHandler<MouseEvent>>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = use_menu_context();
    let dom_id = ctx.item_dom_id(&value);
    let reg_val = value.clone();
    let reg_id = dom_id.clone();
    use_effect(use_reactive(
        (&reg_val, &reg_id, &disabled),
        move |(value, dom_id, disabled)| {
            ctx.register_item(MenuItemEntry {
                value,
                dom_id,
                disabled,
            });
        },
    ));

    let attrs = part_attrs(mn::SCOPE, mn::ITEM, AttrOptions::new().disabled(disabled));

    rsx! {
        button {
            id: dom_id,
            r#type: "button",
            role: "menuitem",
            disabled: disabled,
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-disabled": attrs.disabled,
            onclick: move |evt| {
                if !disabled {
                    if let Some(cb) = onclick {
                        cb.call(evt);
                    }
                    ctx.select(value.clone());
                }
            },
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Separator(#[props(extends = GlobalAttributes)] attributes: Vec<Attribute>) -> Element {
    let attrs = part_attrs(mn::SCOPE, mn::SEPARATOR, AttrOptions::new());
    rsx! {
        div {
            role: "separator",
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            ..attributes,
        }
    }
}
