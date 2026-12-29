//! Headless Popover compound component driven by [`PopoverMachine`].
//!
//! Includes outside-click & Escape dismissal, viewport-clamped anchor positioning,
//! and focus return to trigger on Escape.

use aeon_core::{anatomy::popover as pop, part_attrs, AttrOptions};
use aeon_primitives::{PopoverContext, PopoverEvent, PopoverMachine};
use dioxus::prelude::*;

use crate::dom::{
    attr_str, focus_element_by_id, next_uid, use_anchor_position, use_dismissable_layer,
};
use crate::hooks::{use_aeon_machine_with, use_prop_ref, use_synced_prop, AeonMachineHandle};

#[derive(Clone, Copy)]
pub struct PopoverHandle {
    machine: AeonMachineHandle<PopoverMachine>,
    controlled_open: Signal<Option<bool>>,
    on_open_change: CopyValue<Option<EventHandler<bool>>>,
    root_id: CopyValue<String>,
    base_id: CopyValue<String>,
}

impl PopoverHandle {
    pub fn is_open(&self) -> bool {
        (self.controlled_open)().unwrap_or_else(|| self.machine.context().open)
    }

    pub fn send(&self, event: PopoverEvent) {
        let prev = self.machine.peek_snapshot().context.open;
        self.machine.send(event);
        let next = self.machine.peek_snapshot().context.open;
        if next != prev {
            if let Some(cb) = (self.on_open_change)() {
                cb.call(next);
            }
        }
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
}

pub fn use_popover_context() -> PopoverHandle {
    use_context::<PopoverHandle>()
}

#[component]
pub fn Root(
    #[props(default)] open: Option<bool>,
    #[props(default)] default_open: bool,
    #[props(default)] on_open_change: Option<EventHandler<bool>>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let machine = use_aeon_machine_with::<PopoverMachine>(PopoverContext {
        open: open.unwrap_or(default_open),
    });
    let controlled_sig = use_synced_prop(open);
    let on_change_ref = use_prop_ref(on_open_change);

    use_effect(use_reactive((&open,), move |(open,)| {
        if let Some(o) = open {
            if machine.peek_snapshot().context.open != o {
                machine.send(PopoverEvent::SetOpen(o));
            }
        }
    }));

    let user_id = attr_str(&attributes, "id");
    let base_id = use_hook(|| CopyValue::new(next_uid("popover")));
    let root_id_val = user_id
        .clone()
        .unwrap_or_else(|| format!("{}-root", base_id.read()));
    let root_id = use_hook(|| CopyValue::new(root_id_val.clone()));

    let ctx = use_context_provider(|| PopoverHandle {
        machine,
        controlled_open: controlled_sig,
        on_open_change: on_change_ref,
        root_id,
        base_id,
    });

    let is_open = ctx.is_open();
    let tid = ctx.trigger_id();
    use_dismissable_layer(
        ctx.root_id(),
        is_open,
        Callback::new(move |_| ctx.send(PopoverEvent::PointerDownOutside)),
        Callback::new(move |_| {
            ctx.send(PopoverEvent::Escape);
            focus_element_by_id(&tid);
        }),
    );

    let attrs = part_attrs(
        pop::SCOPE,
        pop::ROOT,
        AttrOptions::new().state(if is_open { "open" } else { "closed" }),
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
    #[props(default)] onclick: Option<EventHandler<MouseEvent>>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = use_popover_context();
    let open = ctx.is_open();
    let attrs = part_attrs(
        pop::SCOPE,
        pop::TRIGGER,
        AttrOptions::new().state(if open { "open" } else { "closed" }),
    );

    rsx! {
        button {
            id: ctx.trigger_id(),
            r#type: "button",
            aria_expanded: if open { "true" } else { "false" },
            aria_haspopup: "dialog",
            aria_controls: open.then(|| ctx.content_id()),
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            onclick: move |evt| {
                if let Some(cb) = onclick {
                    cb.call(evt);
                }
                ctx.send(PopoverEvent::Toggle);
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
    let ctx = use_popover_context();
    let open = ctx.is_open();
    let pos_id = ctx.positioner_id();

    use_anchor_position(ctx.trigger_id(), pos_id.clone(), open, false);

    if !open {
        return rsx! {};
    }
    let attrs = part_attrs(pop::SCOPE, pop::POSITIONER, AttrOptions::new().state("open"));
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
    let ctx = use_popover_context();
    if !ctx.is_open() {
        return rsx! {};
    }
    let attrs = part_attrs(pop::SCOPE, pop::CONTENT, AttrOptions::new().state("open"));
    let tid = ctx.trigger_id();

    rsx! {
        div {
            id: ctx.content_id(),
            role: "dialog",
            tabindex: "-1",
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            onkeydown: move |evt: KeyboardEvent| {
                if matches!(evt.key(), Key::Escape) {
                    ctx.send(PopoverEvent::Escape);
                    focus_element_by_id(&tid);
                }
            },
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Arrow(#[props(extends = GlobalAttributes)] attributes: Vec<Attribute>) -> Element {
    let attrs = part_attrs(pop::SCOPE, pop::ARROW, AttrOptions::new());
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
pub fn CloseTrigger(
    #[props(default)] onclick: Option<EventHandler<MouseEvent>>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = use_popover_context();
    let attrs = part_attrs(pop::SCOPE, pop::CLOSE_TRIGGER, AttrOptions::new());
    let tid = ctx.trigger_id();

    rsx! {
        button {
            r#type: "button",
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            onclick: move |evt| {
                if let Some(cb) = onclick {
                    cb.call(evt);
                }
                ctx.send(PopoverEvent::Close);
                focus_element_by_id(&tid);
            },
            ..attributes,
            {children}
        }
    }
}
