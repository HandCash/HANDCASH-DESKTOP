//! Headless Tooltip compound component driven by [`PopoverMachine`].
//!
//! Includes `aria-describedby` linkage, optional hover open delay, and top-centered
//! viewport-clamped anchor positioning.

use aeon_core::{anatomy::tooltip as tip, part_attrs, AttrOptions};
use aeon_primitives::{PopoverContext, PopoverEvent, PopoverMachine};
use dioxus::prelude::*;

use crate::dom::{next_uid, sleep_ms, use_anchor_position_with, AnchorPlacement};
use crate::hooks::{use_aeon_machine_with, use_prop_ref, AeonMachineHandle};

#[derive(Clone, Copy)]
pub struct TooltipHandle {
    machine: AeonMachineHandle<PopoverMachine>,
    open_delay_ms: CopyValue<u64>,
    hover_gen: CopyValue<u64>,
    base_id: CopyValue<String>,
}

impl TooltipHandle {
    pub fn is_open(&self) -> bool {
        self.machine.context().open
    }

    pub fn send(&self, event: PopoverEvent) {
        self.machine.send(event);
    }

    pub fn schedule_open(&self) {
        let mut gen = self.hover_gen;
        let next = gen().wrapping_add(1);
        gen.set(next);
        let delay = (self.open_delay_ms)();
        if delay == 0 {
            self.machine.send(PopoverEvent::Open);
            return;
        }
        let machine = self.machine;
        spawn(async move {
            sleep_ms(delay).await;
            if gen() == next {
                machine.send(PopoverEvent::Open);
            }
        });
    }

    pub fn cancel_and_close(&self) {
        let mut gen = self.hover_gen;
        let next = gen().wrapping_add(1);
        gen.set(next);
        self.machine.send(PopoverEvent::Close);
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

pub fn use_tooltip_context() -> TooltipHandle {
    use_context::<TooltipHandle>()
}

#[component]
pub fn Root(
    #[props(default)] default_open: bool,
    #[props(default = 220)] open_delay_ms: u64,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let machine = use_aeon_machine_with::<PopoverMachine>(PopoverContext { open: default_open });
    let delay_ref = use_prop_ref(open_delay_ms);
    let hover_gen = use_hook(|| CopyValue::new(0_u64));
    let base_id = use_hook(|| CopyValue::new(next_uid("tooltip")));

    let ctx = use_context_provider(|| TooltipHandle {
        machine,
        open_delay_ms: delay_ref,
        hover_gen,
        base_id,
    });
    let attrs = part_attrs(
        tip::SCOPE,
        tip::ROOT,
        AttrOptions::new().state(if ctx.is_open() { "open" } else { "closed" }),
    );

    rsx! {
        span {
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
    let ctx = use_tooltip_context();
    let open = ctx.is_open();
    let attrs = part_attrs(
        tip::SCOPE,
        tip::TRIGGER,
        AttrOptions::new().state(if open { "open" } else { "closed" }),
    );

    rsx! {
        span {
            id: ctx.trigger_id(),
            tabindex: "0",
            aria_describedby: open.then(|| ctx.content_id()),
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            onmouseenter: move |_| ctx.schedule_open(),
            onmouseleave: move |_| ctx.cancel_and_close(),
            onfocus: move |_| ctx.send(PopoverEvent::Open),
            onblur: move |_| ctx.cancel_and_close(),
            onkeydown: move |evt: KeyboardEvent| {
                if matches!(evt.key(), Key::Escape) {
                    ctx.cancel_and_close();
                }
            },
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Positioner(
    #[props(default = AnchorPlacement::Top)] placement: AnchorPlacement,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = use_tooltip_context();
    let open = ctx.is_open();
    let pos_id = ctx.positioner_id();

    use_anchor_position_with(ctx.trigger_id(), pos_id.clone(), open, false, placement);

    if !open {
        return rsx! {};
    }
    let attrs = part_attrs(tip::SCOPE, tip::POSITIONER, AttrOptions::new().state("open"));
    rsx! {
        span {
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
    let ctx = use_tooltip_context();
    if !ctx.is_open() {
        return rsx! {};
    }
    let attrs = part_attrs(tip::SCOPE, tip::CONTENT, AttrOptions::new().state("open"));
    rsx! {
        span {
            id: ctx.content_id(),
            role: "tooltip",
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Arrow(#[props(extends = GlobalAttributes)] attributes: Vec<Attribute>) -> Element {
    let attrs = part_attrs(tip::SCOPE, tip::ARROW, AttrOptions::new());
    rsx! {
        span {
            aria_hidden: "true",
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            ..attributes,
        }
    }
}
