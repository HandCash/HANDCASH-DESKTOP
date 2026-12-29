//! Headless Checkbox compound component driven by [`ToggleMachine`].

use aeon_core::{anatomy::checkbox as cb, part_attrs, AttrOptions};
use aeon_primitives::{toggle_state_attr, ToggleContext, ToggleEvent, ToggleMachine};
use dioxus::prelude::*;

use crate::hooks::{use_aeon_machine_with, use_prop_ref, use_synced_prop, AeonMachineHandle};

#[derive(Clone, Copy)]
struct CheckboxCtx {
    machine: AeonMachineHandle<ToggleMachine>,
    controlled_checked: Signal<Option<bool>>,
    disabled: Signal<bool>,
    on_checked_change: CopyValue<Option<EventHandler<bool>>>,
}

impl CheckboxCtx {
    fn is_checked(&self) -> bool {
        (self.controlled_checked)().unwrap_or_else(|| self.machine.context().checked)
    }

    fn is_disabled(&self) -> bool {
        (self.disabled)()
    }

    fn state_attr(&self) -> String {
        toggle_state_attr(self.is_checked(), self.machine.state().interaction())
    }

    fn toggle(&self) {
        if self.is_disabled() {
            return;
        }
        let next = !self.is_checked();
        if (self.controlled_checked)().is_some() {
            if let Some(cb) = (self.on_checked_change)() {
                cb.call(next);
            }
        } else {
            self.machine.send(ToggleEvent::Toggle);
            let resolved = self.machine.peek_snapshot().context.checked;
            if let Some(cb) = (self.on_checked_change)() {
                cb.call(resolved);
            }
        }
    }
}

fn use_checkbox_ctx() -> CheckboxCtx {
    use_context::<CheckboxCtx>()
}

#[component]
pub fn Root(
    #[props(default)] checked: Option<bool>,
    #[props(default)] default_checked: bool,
    #[props(default)] disabled: bool,
    #[props(default)] on_checked_change: Option<EventHandler<bool>>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    #[props(default)] children: Option<Element>,
) -> Element {
    let machine = use_aeon_machine_with::<ToggleMachine>(ToggleContext {
        checked: checked.unwrap_or(default_checked),
        disabled,
    });
    let controlled_sig = use_synced_prop(checked);
    let disabled_sig = use_synced_prop(disabled);
    let on_change_ref = use_prop_ref(on_checked_change);

    use_effect(use_reactive((&checked,), move |(checked,)| {
        if let Some(c) = checked {
            if machine.peek_snapshot().context.checked != c {
                machine.send(ToggleEvent::SetChecked(c));
            }
        }
    }));

    let ctx = use_context_provider(|| CheckboxCtx {
        machine,
        controlled_checked: controlled_sig,
        disabled: disabled_sig,
        on_checked_change: on_change_ref,
    });

    let attrs = part_attrs(
        cb::SCOPE,
        cb::ROOT,
        AttrOptions::new()
            .state(ctx.state_attr())
            .disabled(ctx.is_disabled()),
    );

    rsx! {
        label {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            "data-disabled": attrs.disabled,
            onclick: move |_| ctx.toggle(),
            ..attributes,
            if let Some(children) = children {
                {children}
            } else {
                Control {
                    Indicator {}
                }
            }
        }
    }
}

#[component]
pub fn Control(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    #[props(default)] children: Option<Element>,
) -> Element {
    let ctx = use_checkbox_ctx();
    let checked = ctx.is_checked();
    let disabled = ctx.is_disabled();
    let attrs = part_attrs(
        cb::SCOPE,
        cb::CONTROL,
        AttrOptions::new()
            .state(ctx.state_attr())
            .disabled(disabled),
    );

    rsx! {
        span {
            role: "checkbox",
            aria_checked: if checked { "true" } else { "false" },
            tabindex: if disabled { "-1" } else { "0" },
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            "data-disabled": attrs.disabled,
            onclick: move |evt: MouseEvent| {
                evt.stop_propagation();
                ctx.toggle();
            },
            onkeydown: move |evt: KeyboardEvent| {
                if matches!(evt.key(), Key::Enter)
                    || matches!(evt.key(), Key::Character(ref s) if s == " ")
                {
                    evt.prevent_default();
                    ctx.toggle();
                }
            },
            onpointerdown: move |_| {
                if !ctx.is_disabled() {
                    ctx.machine.send(ToggleEvent::PointerDown);
                }
            },
            onpointerup: move |_| ctx.machine.send(ToggleEvent::PointerUp),
            onpointerleave: move |_| ctx.machine.send(ToggleEvent::PointerLeave),
            ..attributes,
            if let Some(children) = children {
                {children}
            }
        }
    }
}

#[component]
pub fn Indicator(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    #[props(default)] children: Option<Element>,
) -> Element {
    let ctx = use_checkbox_ctx();
    let checked = ctx.is_checked();
    let attrs = part_attrs(
        cb::SCOPE,
        cb::INDICATOR,
        AttrOptions::new().state(ctx.state_attr()),
    );

    rsx! {
        span {
            aria_hidden: "true",
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            ..attributes,
            if checked {
                if let Some(children) = children {
                    {children}
                } else {
                    "✓"
                }
            }
        }
    }
}

#[component]
pub fn Label(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let attrs = part_attrs(cb::SCOPE, cb::LABEL, AttrOptions::new());
    rsx! {
        span {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn HiddenInput(
    #[props(into, default)] name: Option<String>,
    #[props(into, default)] value: Option<String>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
) -> Element {
    let ctx = use_checkbox_ctx();
    let attrs = part_attrs(cb::SCOPE, cb::HIDDEN_INPUT, AttrOptions::new());

    rsx! {
        input {
            r#type: "checkbox",
            name: name,
            value: value,
            checked: ctx.is_checked(),
            readonly: true,
            tabindex: "-1",
            aria_hidden: "true",
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            ..attributes,
        }
    }
}
