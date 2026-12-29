//! Headless PinInput compound component for OTP / verification code entry.
//!
//! Features auto-advance on character input, backspace focus return, arrow navigation,
//! and completion callback when all cells are filled.

use aeon_core::{anatomy::pin_input as pin, part_attrs, AttrOptions};
use dioxus::prelude::*;

use crate::dom::{focus_element_by_id, next_uid};
use crate::hooks::{use_prop_ref, use_synced_prop};

#[derive(Clone, Copy)]
pub struct PinInputHandle {
    cells: Signal<Vec<String>>,
    length: Signal<usize>,
    base_id: CopyValue<String>,
    on_complete: CopyValue<Option<EventHandler<String>>>,
    on_change: CopyValue<Option<EventHandler<String>>>,
}

impl PinInputHandle {
    pub fn cell_id(&self, index: usize) -> String {
        format!("{}-cell-{index}", self.base_id.read())
    }

    pub fn value_at(&self, index: usize) -> String {
        self.cells
            .read()
            .get(index)
            .cloned()
            .unwrap_or_default()
    }

    pub fn joined(&self) -> String {
        self.cells.read().concat()
    }

    pub fn is_complete(&self) -> bool {
        let len = *self.length.read();
        let cells = self.cells.read();
        cells.len() >= len && cells.iter().take(len).all(|c| !c.is_empty())
    }

    pub fn set_cell(&self, index: usize, raw: String) {
        let len = *self.length.peek();
        if index >= len {
            return;
        }
        let chars: Vec<char> = raw.chars().filter(|c| !c.is_whitespace()).collect();
        let mut cells = self.cells;
        cells.with_mut(|vec| {
            if vec.len() < len {
                vec.resize(len, String::new());
            }
            if chars.is_empty() {
                vec[index].clear();
            } else if chars.len() == 1 {
                vec[index] = chars[0].to_string();
            } else {
                // Support pasting multiple digits across cells starting at `index`.
                for (offset, ch) in chars.iter().enumerate() {
                    if index + offset < len {
                        vec[index + offset] = ch.to_string();
                    }
                }
            }
        });

        let joined = self.cells.peek().concat();
        if let Some(cb) = (self.on_change)() {
            cb.call(joined.clone());
        }
        if !chars.is_empty() {
            let next_focus = (index + chars.len()).min(len - 1);
            if next_focus != index {
                focus_element_by_id(&self.cell_id(next_focus));
            }
        }
        if self.cells.peek().iter().take(len).all(|c| !c.is_empty()) {
            if let Some(cb) = (self.on_complete)() {
                cb.call(joined);
            }
        }
    }

    pub fn handle_keydown(&self, index: usize, evt: KeyboardEvent) {
        let len = *self.length.peek();
        match evt.key() {
            Key::Backspace => {
                if self.value_at(index).is_empty() && index > 0 {
                    focus_element_by_id(&self.cell_id(index - 1));
                }
            }
            Key::ArrowLeft if index > 0 => {
                evt.prevent_default();
                focus_element_by_id(&self.cell_id(index - 1));
            }
            Key::ArrowRight if index + 1 < len => {
                evt.prevent_default();
                focus_element_by_id(&self.cell_id(index + 1));
            }
            _ => {}
        }
    }
}

pub fn use_pin_input_context() -> PinInputHandle {
    use_context::<PinInputHandle>()
}

#[component]
pub fn Root(
    #[props(default = 4)] length: usize,
    #[props(default)] on_change: Option<EventHandler<String>>,
    #[props(default)] on_complete: Option<EventHandler<String>>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let clamped = length.max(1);
    let cells = use_signal(move || vec![String::new(); clamped]);
    let length_sig = use_synced_prop(clamped);
    let base_id = use_hook(|| CopyValue::new(next_uid("pin")));
    let on_complete_ref = use_prop_ref(on_complete);
    let on_change_ref = use_prop_ref(on_change);

    let ctx = use_context_provider(|| PinInputHandle {
        cells,
        length: length_sig,
        base_id,
        on_complete: on_complete_ref,
        on_change: on_change_ref,
    });

    let state = if ctx.is_complete() { "complete" } else { "incomplete" };
    let attrs = part_attrs(pin::SCOPE, pin::ROOT, AttrOptions::new().state(state));

    rsx! {
        div {
            role: "group",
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
    index: usize,
    #[props(default)] masked: bool,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
) -> Element {
    let ctx = use_pin_input_context();
    let val = ctx.value_at(index);
    let state = if val.is_empty() { "empty" } else { "filled" };
    let attrs = part_attrs(pin::SCOPE, pin::INPUT, AttrOptions::new().state(state));

    rsx! {
        input {
            id: ctx.cell_id(index),
            r#type: if masked { "password" } else { "text" },
            inputmode: "numeric",
            autocomplete: "one-time-code",
            maxlength: "1",
            aria_label: format!("Digit {}", index + 1),
            value: val,
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            oninput: move |evt: FormEvent| ctx.set_cell(index, evt.value()),
            onkeydown: move |evt: KeyboardEvent| ctx.handle_keydown(index, evt),
            ..attributes,
        }
    }
}
