//! Headless FileUpload compound component driven by [`FileUploadMachine`].
//!
//! Supports drag-and-drop as well as native `<input type="file">` selection,
//! selected file preview, and clear triggers.

use aeon_core::{anatomy::file_upload as fu, part_attrs, AttrOptions};
use aeon_primitives::{FileUploadEvent, FileUploadMachine, FileUploadPhase};
use dioxus::prelude::*;

use crate::dom::{click_element_by_id, next_uid};
use crate::hooks::{use_aeon_machine, AeonMachineHandle};

#[derive(Clone, Copy)]
pub struct FileUploadHandle {
    machine: AeonMachineHandle<FileUploadMachine>,
    input_id: CopyValue<String>,
    selected_files: Signal<Vec<String>>,
}

impl FileUploadHandle {
    pub fn phase(&self) -> FileUploadPhase {
        self.machine.state()
    }

    pub fn send(&self, event: FileUploadEvent) {
        if matches!(event, FileUploadEvent::Reset) {
            let mut files = self.selected_files;
            files.set(Vec::new());
        }
        self.machine.send(event);
    }

    pub fn input_id(&self) -> String {
        self.input_id.read().clone()
    }

    pub fn files(&self) -> Vec<String> {
        self.selected_files.read().clone()
    }

    pub fn set_files(&self, names: Vec<String>) {
        let mut files = self.selected_files;
        files.set(names);
    }

    pub fn open_picker(&self) {
        click_element_by_id(&self.input_id());
    }
}

pub fn use_file_upload_context() -> FileUploadHandle {
    use_context::<FileUploadHandle>()
}

#[component]
pub fn Root(
    #[props(default)] machine: Option<AeonMachineHandle<FileUploadMachine>>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let internal = use_aeon_machine::<FileUploadMachine>();
    let resolved = machine.unwrap_or(internal);
    let base = use_hook(|| next_uid("upload"));
    let input_id = use_hook(|| CopyValue::new(format!("{base}-input")));
    let selected_files = use_signal(Vec::<String>::new);

    let ctx = use_context_provider(|| FileUploadHandle {
        machine: resolved,
        input_id,
        selected_files,
    });
    let attrs = part_attrs(
        fu::SCOPE,
        fu::ROOT,
        AttrOptions::new().state(ctx.phase().as_str()),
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
pub fn Dropzone(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = use_file_upload_context();
    let attrs = part_attrs(
        fu::SCOPE,
        fu::DROPZONE,
        AttrOptions::new().state(ctx.phase().as_str()),
    );

    rsx! {
        div {
            role: "button",
            tabindex: "0",
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            onclick: move |_| ctx.open_picker(),
            onkeydown: move |evt: KeyboardEvent| {
                if matches!(evt.key(), Key::Enter)
                    || matches!(evt.key(), Key::Character(ref s) if s == " ")
                {
                    evt.prevent_default();
                    ctx.open_picker();
                }
            },
            ondragover: move |evt| {
                evt.prevent_default();
                ctx.send(FileUploadEvent::DragOver);
            },
            ondragleave: move |_| ctx.send(FileUploadEvent::DragLeave),
            ondrop: move |evt| {
                evt.prevent_default();
                ctx.send(FileUploadEvent::DropAccept);
            },
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Input(
    #[props(into, default)] accept: Option<String>,
    #[props(default)] multiple: bool,
    #[props(default)] on_files_change: Option<EventHandler<Vec<String>>>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
) -> Element {
    let ctx = use_file_upload_context();
    let attrs = part_attrs(fu::SCOPE, fu::INPUT, AttrOptions::new());
    rsx! {
        input {
            id: ctx.input_id(),
            r#type: "file",
            accept: accept,
            multiple: multiple,
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            onchange: move |evt: FormEvent| {
                let raw = evt.value();
                let names: Vec<String> = raw
                    .split(',')
                    .map(|s| {
                        s.trim()
                            .rsplit(['\\', '/'])
                            .next()
                            .unwrap_or("")
                            .to_string()
                    })
                    .filter(|s| !s.is_empty())
                    .collect();
                if !names.is_empty() {
                    ctx.set_files(names.clone());
                    ctx.send(FileUploadEvent::DropAccept);
                    if let Some(cb) = on_files_change {
                        cb.call(names);
                    }
                }
            },
            ..attributes,
        }
    }
}

#[component]
pub fn Preview(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    #[props(default)] children: Option<Element>,
) -> Element {
    let ctx = use_file_upload_context();
    let files = ctx.files();
    if files.is_empty() && children.is_none() {
        return rsx! {};
    }
    let attrs = part_attrs(fu::SCOPE, fu::PREVIEW, AttrOptions::new());
    rsx! {
        div {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            ..attributes,
            if let Some(children) = children {
                {children}
            } else {
                span { "{files.join(\", \")}" }
            }
        }
    }
}

#[component]
pub fn Label(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let attrs = part_attrs(fu::SCOPE, fu::LABEL, AttrOptions::new());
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
pub fn Hint(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let attrs = part_attrs(fu::SCOPE, fu::HINT, AttrOptions::new());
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
pub fn RejectionMessage(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    #[props(default)] children: Option<Element>,
) -> Element {
    let ctx = use_file_upload_context();
    if ctx.phase() != FileUploadPhase::Rejected {
        return rsx! {};
    }
    let attrs = part_attrs(
        fu::SCOPE,
        fu::REJECTION_MESSAGE,
        AttrOptions::new().state("rejected"),
    );
    rsx! {
        p {
            role: "alert",
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            ..attributes,
            if let Some(children) = children {
                {children}
            } else {
                "File rejected."
            }
        }
    }
}

#[component]
pub fn ClearTrigger(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = use_file_upload_context();
    let attrs = part_attrs(fu::SCOPE, fu::CLEAR_TRIGGER, AttrOptions::new());
    rsx! {
        button {
            r#type: "button",
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            onclick: move |_| ctx.send(FileUploadEvent::Reset),
            ..attributes,
            {children}
        }
    }
}
