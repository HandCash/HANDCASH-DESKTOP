//! Headless Field compound component driven by parallel [`FieldMachine`].
//!
//! - `data-aeon-state` carries the primary visual face (`pending > invalid > dirty > idle`)
//! - `data-aeon-interaction`, `data-aeon-validation`, `data-aeon-submission` expose orthogonal regions.

use aeon_core::{
    anatomy::field as fld, part_attrs, part_only_attrs, AttrOptions, FieldFace, FieldRegions,
};
use aeon_primitives::{FieldEvent, FieldMachine, FieldState};
use dioxus::prelude::*;

use crate::hooks::{use_aeon_machine, AeonMachineHandle};

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct FieldHandle {
    machine: AeonMachineHandle<FieldMachine>,
}

impl FieldHandle {
    pub fn state(&self) -> FieldState {
        self.machine.state()
    }

    pub fn face(&self) -> FieldFace {
        self.state().face()
    }

    pub fn regions(&self) -> FieldRegions {
        self.state().regions()
    }

    pub fn is_invalid(&self) -> bool {
        self.state().is_invalid()
    }

    pub fn is_pending(&self) -> bool {
        self.state().is_pending()
    }

    pub fn send(&self, event: FieldEvent) {
        self.machine.send(event);
    }
}

pub fn use_field_context() -> FieldHandle {
    use_context::<FieldHandle>()
}

#[component]
pub fn Root(
    #[props(default)] machine: Option<AeonMachineHandle<FieldMachine>>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let internal = use_aeon_machine::<FieldMachine>();
    let resolved = machine.unwrap_or(internal);
    let handle = use_context_provider(|| FieldHandle { machine: resolved });
    let face = handle.face();
    let regions = handle.regions();
    let attrs = part_attrs(fld::SCOPE, fld::ROOT, AttrOptions::new().state(face.as_str()));

    rsx! {
        div {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            "data-aeon-interaction": regions.interaction,
            "data-aeon-validation": regions.validation,
            "data-aeon-submission": regions.submission,
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Label(
    #[props(into, default)] r#for: Option<String>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let attrs = part_only_attrs(fld::LABEL, AttrOptions::new());
    rsx! {
        label {
            r#for: r#for,
            "data-aeon-part": attrs.part,
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Control(
    #[props(default)] validate: Option<Callback<String, bool>>,
    #[props(into, default)] value: Option<String>,
    #[props(into, default)] placeholder: Option<String>,
    #[props(into, default)] input_type: Option<String>,
    #[props(into, default)] name: Option<String>,
    #[props(default)] disabled: bool,
    #[props(default)] oninput: Option<EventHandler<FormEvent>>,
    #[props(default)] onblur: Option<EventHandler<FocusEvent>>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
) -> Element {
    let ctx = use_field_context();
    let invalid = ctx.is_invalid();
    let attrs = part_only_attrs(fld::CONTROL, AttrOptions::new());

    rsx! {
        input {
            name: name,
            r#type: input_type.unwrap_or_else(|| "text".to_string()),
            value: value,
            placeholder: placeholder,
            disabled: disabled,
            aria_invalid: invalid.then_some("true"),
            "data-aeon-part": attrs.part,
            oninput: move |evt: FormEvent| {
                let val = evt.value();
                ctx.send(FieldEvent::Input);
                let ok = validate.map(|f| f.call(val)).unwrap_or(true);
                ctx.send(FieldEvent::Validate(ok));
                if let Some(cb) = oninput {
                    cb.call(evt);
                }
            },
            onblur: move |evt: FocusEvent| {
                ctx.send(FieldEvent::Blur);
                if let Some(cb) = onblur {
                    cb.call(evt);
                }
            },
            ..attributes,
        }
    }
}

#[component]
pub fn Textarea(
    #[props(default)] validate: Option<Callback<String, bool>>,
    #[props(into, default)] value: Option<String>,
    #[props(into, default)] placeholder: Option<String>,
    #[props(into, default)] name: Option<String>,
    #[props(default)] disabled: bool,
    #[props(default)] oninput: Option<EventHandler<FormEvent>>,
    #[props(default)] onblur: Option<EventHandler<FocusEvent>>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
) -> Element {
    let ctx = use_field_context();
    let invalid = ctx.is_invalid();
    let attrs = part_only_attrs(fld::TEXTAREA, AttrOptions::new());

    rsx! {
        textarea {
            name: name,
            value: value,
            placeholder: placeholder,
            disabled: disabled,
            aria_invalid: invalid.then_some("true"),
            "data-aeon-part": attrs.part,
            oninput: move |evt: FormEvent| {
                let val = evt.value();
                ctx.send(FieldEvent::Input);
                let ok = validate.map(|f| f.call(val)).unwrap_or(true);
                ctx.send(FieldEvent::Validate(ok));
                if let Some(cb) = oninput {
                    cb.call(evt);
                }
            },
            onblur: move |evt: FocusEvent| {
                ctx.send(FieldEvent::Blur);
                if let Some(cb) = onblur {
                    cb.call(evt);
                }
            },
            ..attributes,
        }
    }
}

#[component]
pub fn Message(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    #[props(default)] children: Option<Element>,
) -> Element {
    let ctx = use_field_context();
    if !ctx.is_invalid() {
        return rsx! {};
    }
    let attrs = part_only_attrs(fld::MESSAGE, AttrOptions::new().state("invalid"));

    rsx! {
        p {
            role: "alert",
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            ..attributes,
            if let Some(children) = children {
                {children}
            } else {
                "Check this field."
            }
        }
    }
}

#[component]
pub fn Hint(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let attrs = part_only_attrs(fld::HINT, AttrOptions::new());
    rsx! {
        p {
            "data-aeon-part": attrs.part,
            ..attributes,
            {children}
        }
    }
}
