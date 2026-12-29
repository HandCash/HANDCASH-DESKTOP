//! Headless Dialog compound component driven by [`DialogMachine`].
//!
//! Provides modal focus trapping, initial focus on open, document-level Escape dismissal,
//! ref-counted body scroll lock, and focus restoration on close.

use aeon_core::{anatomy::dialog as dlg, part_attrs, AttrOptions, ViewportInsets};
use aeon_primitives::{DialogContext, DialogEvent, DialogMachine};
use dioxus::prelude::*;

use crate::app_shell::try_use_app_shell_context;
use crate::dom::{has_attr, merge_style_attr, next_uid, use_focus_trap};
use crate::hooks::{use_aeon_machine_with, use_prop_ref, use_synced_prop, AeonMachineHandle};

#[derive(Clone, Copy)]
pub struct DialogHandle {
    machine: AeonMachineHandle<DialogMachine>,
    controlled_open: Signal<Option<bool>>,
    on_open_change: CopyValue<Option<EventHandler<bool>>>,
    base_id: CopyValue<String>,
}

impl DialogHandle {
    pub fn is_open(&self) -> bool {
        (self.controlled_open)().unwrap_or_else(|| self.machine.context().open)
    }

    pub fn send(&self, event: DialogEvent) {
        let prev = self.machine.peek_snapshot().context.open;
        self.machine.send(event);
        let next = self.machine.peek_snapshot().context.open;
        if next != prev {
            if let Some(cb) = (self.on_open_change)() {
                cb.call(next);
            }
        }
    }

    pub fn content_id(&self) -> String {
        format!("{}-content", self.base_id.read())
    }

    pub fn title_id(&self) -> String {
        format!("{}-title", self.base_id.read())
    }

    pub fn description_id(&self) -> String {
        format!("{}-desc", self.base_id.read())
    }
}

pub fn use_dialog_context() -> DialogHandle {
    use_context::<DialogHandle>()
}

#[component]
pub fn Root(
    #[props(default)] open: Option<bool>,
    #[props(default)] default_open: bool,
    #[props(default)] on_open_change: Option<EventHandler<bool>>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let machine = use_aeon_machine_with::<DialogMachine>(DialogContext {
        open: open.unwrap_or(default_open),
    });
    let controlled_sig = use_synced_prop(open);
    let on_change_ref = use_prop_ref(on_open_change);

    use_effect(use_reactive((&open,), move |(open,)| {
        if let Some(o) = open {
            if machine.peek_snapshot().context.open != o {
                machine.send(DialogEvent::SetOpen(o));
            }
        }
    }));

    let base_id = use_hook(|| CopyValue::new(next_uid("dialog")));

    let ctx = use_context_provider(|| DialogHandle {
        machine,
        controlled_open: controlled_sig,
        on_open_change: on_change_ref,
        base_id,
    });

    let attrs = part_attrs(
        dlg::SCOPE,
        dlg::ROOT,
        AttrOptions::new().state(if ctx.is_open() { "open" } else { "closed" }),
    );

    rsx! {
        div {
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
    let ctx = use_dialog_context();
    let open = ctx.is_open();
    let attrs = part_attrs(
        dlg::SCOPE,
        dlg::TRIGGER,
        AttrOptions::new().state(if open { "open" } else { "closed" }),
    );

    rsx! {
        button {
            r#type: "button",
            aria_haspopup: "dialog",
            aria_expanded: if open { "true" } else { "false" },
            aria_controls: open.then(|| ctx.content_id()),
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            onclick: move |evt| {
                if let Some(cb) = onclick {
                    cb.call(evt);
                }
                ctx.send(DialogEvent::Open);
            },
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Portal(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = use_dialog_context();
    if !ctx.is_open() {
        return rsx! {};
    }
    let attrs = part_attrs(dlg::SCOPE, dlg::PORTAL, AttrOptions::new().state("open"));

    rsx! {
        div {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Backdrop(#[props(extends = GlobalAttributes)] attributes: Vec<Attribute>) -> Element {
    let ctx = use_dialog_context();
    if !ctx.is_open() {
        return rsx! {};
    }
    let attrs = part_attrs(dlg::SCOPE, dlg::BACKDROP, AttrOptions::new().state("open"));

    rsx! {
        div {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            onclick: move |_| ctx.send(DialogEvent::PointerDownOutside),
            ..attributes,
        }
    }
}

#[component]
pub fn Positioner(
    #[props(default)] insets: Option<ViewportInsets>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = use_dialog_context();
    if !ctx.is_open() {
        return rsx! {};
    }
    let attrs = part_attrs(dlg::SCOPE, dlg::POSITIONER, AttrOptions::new().state("open"));
    let resolved_insets = insets.or_else(|| try_use_app_shell_context().and_then(|s| s.insets()));
    let (merged_style, rest_attrs) =
        merge_style_attr(resolved_insets.map(|i| i.to_css_vars()), attributes);

    rsx! {
        div {
            style: merged_style,
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            ..rest_attrs,
            {children}
        }
    }
}

#[component]
pub fn Content(
    #[props(default)] onkeydown: Option<EventHandler<KeyboardEvent>>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = use_dialog_context();
    let open = ctx.is_open();
    let content_id = ctx.content_id();

    use_focus_trap(
        content_id.clone(),
        open,
        Callback::new(move |_| ctx.send(DialogEvent::Escape)),
    );

    if !open {
        return rsx! {};
    }
    let attrs = part_attrs(dlg::SCOPE, dlg::CONTENT, AttrOptions::new().state("open"));

    rsx! {
        div {
            id: content_id,
            role: "dialog",
            aria_modal: "true",
            aria_labelledby: ctx.title_id(),
            aria_describedby: ctx.description_id(),
            tabindex: "-1",
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            onkeydown: move |evt: KeyboardEvent| {
                let is_esc = matches!(evt.key(), Key::Escape);
                if let Some(cb) = onkeydown {
                    cb.call(evt);
                }
                if is_esc {
                    ctx.send(DialogEvent::Escape);
                }
            },
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Title(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = use_dialog_context();
    let attrs = part_attrs(dlg::SCOPE, dlg::TITLE, AttrOptions::new());

    rsx! {
        h2 {
            id: ctx.title_id(),
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Description(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = use_dialog_context();
    let attrs = part_attrs(dlg::SCOPE, dlg::DESCRIPTION, AttrOptions::new());

    rsx! {
        p {
            id: ctx.description_id(),
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn CloseTrigger(
    #[props(default)] onclick: Option<EventHandler<MouseEvent>>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = use_dialog_context();
    let attrs = part_attrs(dlg::SCOPE, dlg::CLOSE_TRIGGER, AttrOptions::new());
    let default_label = (!has_attr(&attributes, "aria-label")).then_some("Close dialog");

    rsx! {
        button {
            r#type: "button",
            aria_label: default_label,
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            onclick: move |evt| {
                if let Some(cb) = onclick {
                    cb.call(evt);
                }
                ctx.send(DialogEvent::Close);
            },
            ..attributes,
            {children}
        }
    }
}
