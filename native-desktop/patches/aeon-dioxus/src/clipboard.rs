//! Headless Clipboard feedback compound component driven by [`ClipboardMachine`].
//!
//! Writes to the system clipboard via `dom::copy_to_clipboard` on Web/Desktop and
//! automatically resets back to `idle` after `timeout_ms`.

use aeon_core::{anatomy::clipboard as cp, part_attrs, AttrOptions, SoundName};
use aeon_primitives::{ClipboardContext, ClipboardEvent, ClipboardMachine, ClipboardState};
use dioxus::prelude::*;

use crate::dom::{copy_to_clipboard, sleep_ms};
use crate::hooks::{use_aeon_machine_with, use_prop_ref, AeonMachineHandle};
use crate::sound::play_sound;

#[derive(Clone, Copy)]
pub struct ClipboardHandle {
    machine: AeonMachineHandle<ClipboardMachine>,
    value: CopyValue<String>,
    on_copy: CopyValue<Option<EventHandler<String>>>,
}

impl ClipboardHandle {
    pub fn state(&self) -> ClipboardState {
        self.machine.state()
    }

    pub fn copy(&self) {
        let value = self.value.read().clone();
        let timeout_ms = self.machine.peek_snapshot().context.timeout_ms;
        self.machine.send(ClipboardEvent::Copy(value.clone()));
        let handle = *self;
        spawn(async move {
            let ok = copy_to_clipboard(value.clone()).await;
            if let Some(cb) = (handle.on_copy)() {
                cb.call(value);
            }
            if ok {
                handle.machine.send(ClipboardEvent::Succeeded);
                play_sound(SoundName::Copy);
            } else {
                handle.machine.send(ClipboardEvent::Failed);
                play_sound(SoundName::Error);
            }
            if timeout_ms > 0 {
                sleep_ms(timeout_ms).await;
                handle.machine.send(ClipboardEvent::Timeout);
            }
        });
    }

    pub fn send(&self, event: ClipboardEvent) {
        self.machine.send(event);
    }
}

pub fn use_clipboard_context() -> ClipboardHandle {
    use_context::<ClipboardHandle>()
}

#[component]
pub fn Root(
    #[props(into)] value: String,
    #[props(default = 1500)] timeout_ms: u64,
    #[props(default)] machine: Option<AeonMachineHandle<ClipboardMachine>>,
    #[props(default)] on_copy: Option<EventHandler<String>>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let internal = use_aeon_machine_with::<ClipboardMachine>(ClipboardContext {
        timeout_ms,
        last_value: None,
    });
    let resolved = machine.unwrap_or(internal);
    let val_ref = use_prop_ref(value);
    let on_copy_ref = use_prop_ref(on_copy);

    let ctx = use_context_provider(|| ClipboardHandle {
        machine: resolved,
        value: val_ref,
        on_copy: on_copy_ref,
    });
    let attrs = part_attrs(
        cp::SCOPE,
        cp::ROOT,
        AttrOptions::new().state(ctx.state().as_str()),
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
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = use_clipboard_context();
    let attrs = part_attrs(
        cp::SCOPE,
        cp::TRIGGER,
        AttrOptions::new().state(ctx.state().as_str()),
    );

    rsx! {
        button {
            r#type: "button",
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            onclick: move |_| ctx.copy(),
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Indicator(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    #[props(default)] children: Option<Element>,
) -> Element {
    let ctx = use_clipboard_context();
    let st = ctx.state();
    let attrs = part_attrs(cp::SCOPE, cp::INDICATOR, AttrOptions::new().state(st.as_str()));

    rsx! {
        span {
            aria_hidden: "true",
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            ..attributes,
            if let Some(children) = children {
                {children}
            } else {
                match st {
                    ClipboardState::Idle => "Copy",
                    ClipboardState::Copying => "Copying…",
                    ClipboardState::Copied => "Copied",
                    ClipboardState::Failed => "Failed",
                }
            }
        }
    }
}

#[component]
pub fn Status(#[props(extends = GlobalAttributes)] attributes: Vec<Attribute>) -> Element {
    let ctx = use_clipboard_context();
    let st = ctx.state();
    let attrs = part_attrs(cp::SCOPE, cp::STATUS, AttrOptions::new().state(st.as_str()));
    let announcement = match st {
        ClipboardState::Idle => "",
        ClipboardState::Copying => "Copying to clipboard",
        ClipboardState::Copied => "Copied to clipboard",
        ClipboardState::Failed => "Copy failed",
    };

    rsx! {
        span {
            role: "status",
            aria_live: "polite",
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            ..attributes,
            "{announcement}"
        }
    }
}
