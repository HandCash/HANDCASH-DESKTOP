//! Headless Toast compound component driven by [`ToastMachine`].
//!
//! Features fixed viewport placement (`bottom-end` default), automatic timeout
//! dismissal when `duration_ms > 0`, and accessible `role="status"` live regions.

use aeon_core::{anatomy::toast as ts, part_attrs, AttrOptions, ViewportInsets};
use aeon_primitives::{ToastContext, ToastEvent, ToastMachine};
use dioxus::prelude::*;

use crate::app_shell::try_use_app_shell_context;
use crate::dom::{has_attr, merge_style_attr, sleep_ms};
use crate::hooks::{use_aeon_machine_with, AeonMachineHandle};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ToastPlacement {
    TopStart,
    TopEnd,
    BottomStart,
    #[default]
    BottomEnd,
}

impl ToastPlacement {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TopStart => "top-start",
            Self::TopEnd => "top-end",
            Self::BottomStart => "bottom-start",
            Self::BottomEnd => "bottom-end",
        }
    }
}

#[derive(Clone, Copy)]
pub struct ToastHandle {
    machine: AeonMachineHandle<ToastMachine>,
}

impl ToastHandle {
    pub fn is_visible(&self) -> bool {
        self.machine.state().is_visible()
    }

    pub fn send(&self, event: ToastEvent) {
        self.machine.send(event);
    }
}

pub fn use_toast_context() -> ToastHandle {
    use_context::<ToastHandle>()
}

#[component]
pub fn Viewport(
    #[props(default)] placement: ToastPlacement,
    #[props(default)] insets: Option<ViewportInsets>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let attrs = part_attrs(ts::SCOPE, ts::VIEWPORT, AttrOptions::new());
    let default_label = (!has_attr(&attributes, "aria-label")).then_some("Notifications");
    let resolved_insets = insets.or_else(|| try_use_app_shell_context().and_then(|s| s.insets()));
    let (merged_style, rest_attrs) =
        merge_style_attr(resolved_insets.map(|i| i.to_css_vars()), attributes);
    rsx! {
        div {
            role: "region",
            aria_label: default_label,
            style: merged_style,
            "data-placement": placement.as_str(),
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            ..rest_attrs,
            {children}
        }
    }
}

#[component]
pub fn Root(
    #[props(default)] machine: Option<AeonMachineHandle<ToastMachine>>,
    #[props(default = 4500)] duration_ms: u64,
    #[props(default)] default_visible: bool,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let internal = use_aeon_machine_with::<ToastMachine>(ToastContext { duration_ms });
    use_hook(|| {
        if machine.is_none() && default_visible {
            internal.send(ToastEvent::Show);
        }
    });
    let resolved = machine.unwrap_or(internal);
    let ctx = use_context_provider(|| ToastHandle { machine: resolved });
    let visible = ctx.is_visible();

    // Auto-dismiss after `duration_ms` while visible (generation counter prevents stale timeouts).
    let mut timer_gen = use_signal(|| 0_u64);
    use_effect(use_reactive((&visible, &duration_ms), move |(visible, ms)| {
        let next_gen = timer_gen.peek().wrapping_add(1);
        timer_gen.set(next_gen);
        if visible && ms > 0 {
            spawn(async move {
                sleep_ms(ms).await;
                if *timer_gen.peek() == next_gen && resolved.state().is_visible() {
                    resolved.send(ToastEvent::Timeout);
                }
            });
        }
    }));

    if !visible {
        return rsx! {};
    }

    let attrs = part_attrs(ts::SCOPE, ts::ROOT, AttrOptions::new().state("visible"));
    rsx! {
        div {
            role: "status",
            aria_live: "polite",
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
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
    let attrs = part_attrs(ts::SCOPE, ts::TITLE, AttrOptions::new());
    rsx! {
        div {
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
    let attrs = part_attrs(ts::SCOPE, ts::DESCRIPTION, AttrOptions::new());
    rsx! {
        div {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn CloseTrigger(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    #[props(default)] children: Option<Element>,
) -> Element {
    let ctx = use_toast_context();
    let attrs = part_attrs(ts::SCOPE, ts::CLOSE_TRIGGER, AttrOptions::new());
    let default_label = (!has_attr(&attributes, "aria-label")).then_some("Dismiss notification");
    rsx! {
        button {
            r#type: "button",
            aria_label: default_label,
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            onclick: move |_| ctx.send(ToastEvent::Dismiss),
            ..attributes,
            if let Some(children) = children {
                {children}
            } else {
                svg {
                    width: "14",
                    height: "14",
                    view_box: "0 0 16 16",
                    fill: "none",
                    "aria-hidden": "true",
                    path {
                        d: "M4 4l8 8M12 4l-8 8",
                        stroke: "currentColor",
                        stroke_width: "1.75",
                        stroke_linecap: "round",
                    }
                }
            }
        }
    }
}
