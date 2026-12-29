//! Headless AppNav section + detail stack compound component driven by [`AppNavMachine`].

use aeon_core::{anatomy::app_nav as an, part_attrs, AttrOptions};
use aeon_primitives::{AppNavChild, AppNavContext, AppNavEvent, AppNavMachine};
use dioxus::prelude::*;

use crate::dom::has_attr;
use crate::hooks::{use_aeon_machine_with, AeonMachineHandle};

#[derive(Clone, Copy)]
pub struct AppNavHandle {
    machine: AeonMachineHandle<AppNavMachine>,
}

impl AppNavHandle {
    pub fn context(&self) -> AppNavContext {
        self.machine.context()
    }

    pub fn section(&self) -> String {
        self.machine.context().section
    }

    pub fn depth(&self) -> usize {
        self.machine.context().depth()
    }

    pub fn current_child(&self) -> Option<AppNavChild> {
        self.machine.context().current_child().cloned()
    }

    pub fn state_attr(&self) -> String {
        self.machine.context().state_attr()
    }

    pub fn send(&self, event: AppNavEvent) {
        self.machine.send(event);
    }
}

pub fn use_app_nav_context() -> AppNavHandle {
    use_context::<AppNavHandle>()
}

#[component]
pub fn Root(
    #[props(into, default = "home".to_string())] default_section: String,
    #[props(default)] machine: Option<AeonMachineHandle<AppNavMachine>>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let internal = use_aeon_machine_with::<AppNavMachine>(AppNavContext::new(default_section));
    let resolved = machine.unwrap_or(internal);
    let ctx = use_context_provider(|| AppNavHandle { machine: resolved });
    let attrs = part_attrs(an::SCOPE, an::ROOT, AttrOptions::new().state(ctx.state_attr()));

    rsx! {
        div {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            "data-aeon-depth": "{ctx.depth()}",
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Rail(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let attrs = part_attrs(an::SCOPE, an::RAIL, AttrOptions::new());
    rsx! {
        nav {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Section(
    #[props(into)] id: String,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = use_app_nav_context();
    let active = ctx.section() == id;
    let attrs = part_attrs(
        an::SCOPE,
        an::SECTION,
        AttrOptions::new()
            .state(if active { "active" } else { "inactive" })
            .highlighted(active),
    );

    rsx! {
        button {
            r#type: "button",
            aria_current: active.then_some("page"),
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            "data-highlighted": attrs.highlighted,
            onclick: move |_| ctx.send(AppNavEvent::SetSection(id.clone())),
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Stage(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = use_app_nav_context();
    let attrs = part_attrs(an::SCOPE, an::STAGE, AttrOptions::new().state(ctx.state_attr()));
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
pub fn Breadcrumb(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let attrs = part_attrs(an::SCOPE, an::BREADCRUMB, AttrOptions::new());
    let default_label = (!has_attr(&attributes, "aria-label")).then_some("Breadcrumb");
    rsx! {
        nav {
            aria_label: default_label,
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Crumb(
    #[props(into, default)] target_id: Option<String>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = use_app_nav_context();
    let attrs = part_attrs(an::SCOPE, an::CRUMB, AttrOptions::new());
    rsx! {
        button {
            r#type: "button",
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            onclick: move |_| match &target_id {
                Some(id) => ctx.send(AppNavEvent::PopTo(id.clone())),
                None => ctx.send(AppNavEvent::Clear),
            },
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Back(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    #[props(default)] children: Option<Element>,
) -> Element {
    let ctx = use_app_nav_context();
    if ctx.depth() == 0 {
        return rsx! {};
    }
    let attrs = part_attrs(an::SCOPE, an::BACK, AttrOptions::new());
    rsx! {
        button {
            r#type: "button",
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            onclick: move |_| ctx.send(AppNavEvent::Pop),
            ..attributes,
            if let Some(children) = children {
                {children}
            } else {
                "← Back"
            }
        }
    }
}
