//! Headless editorial Brochure compound components and `Document` projection.
//!
//! Projects [`aeon_core::BrochureSpec`] onto `[data-aeon-scope="brochure"]` parts so the
//! same component tree renders identically in SSR, WebAssembly, desktop WebView, and
//! print-to-PDF HTML output.

use aeon_core::{
    anatomy::brochure as b, part_attrs, AttrOptions, BrochureLayout, BrochurePageFormat,
    BrochureSpec, SectionBody,
};
use dioxus::prelude::*;

fn page_state(format: BrochurePageFormat, layout: BrochureLayout) -> String {
    format!("{} {}", format.as_str(), layout.as_str())
}

#[component]
pub fn Root(
    #[props(default)] format: BrochurePageFormat,
    #[props(default)] layout: BrochureLayout,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let state = page_state(format, layout);
    let attrs = part_attrs(b::SCOPE, b::ROOT, AttrOptions::new().state(state));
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
pub fn Page(
    #[props(default)] format: BrochurePageFormat,
    #[props(default)] layout: BrochureLayout,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let state = page_state(format, layout);
    let attrs = part_attrs(b::SCOPE, b::PAGE, AttrOptions::new().state(state));
    rsx! {
        article {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            "data-aeon-state": attrs.state,
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Header(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let attrs = part_attrs(b::SCOPE, b::HEADER, AttrOptions::new());
    rsx! {
        header {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn Footer(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let attrs = part_attrs(b::SCOPE, b::FOOTER, AttrOptions::new());
    rsx! {
        footer {
            "data-aeon-scope": attrs.scope,
            "data-aeon-part": attrs.part,
            ..attributes,
            {children}
        }
    }
}

/// Render a complete [`BrochureSpec`] into semantic `[data-aeon-scope="brochure"]` DOM.
#[component]
pub fn Document(
    spec: BrochureSpec,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
) -> Element {
    let format = spec.format;
    let layout = spec.layout;
    rsx! {
        Root {
            format,
            layout,
            attributes,
            Page {
                format,
                layout,
                Header {
                    if !spec.eyebrow.is_empty() {
                        p {
                            "data-aeon-scope": b::SCOPE,
                            "data-aeon-part": b::EYEBROW,
                            "{spec.eyebrow}"
                        }
                    }
                    h1 {
                        "data-aeon-scope": b::SCOPE,
                        "data-aeon-part": b::TITLE,
                        "{spec.title}"
                    }
                    p {
                        "data-aeon-scope": b::SCOPE,
                        "data-aeon-part": b::LEAD,
                        "{spec.lead}"
                    }
                }

                if !spec.metrics.is_empty() {
                    section {
                        "data-aeon-scope": b::SCOPE,
                        "data-aeon-part": b::METRICS,
                        for metric in spec.metrics.iter() {
                            div {
                                "data-aeon-scope": b::SCOPE,
                                "data-aeon-part": b::METRIC,
                                div {
                                    "data-aeon-scope": b::SCOPE,
                                    "data-aeon-part": b::METRIC_VALUE,
                                    "{metric.value}"
                                }
                                div {
                                    "data-aeon-scope": b::SCOPE,
                                    "data-aeon-part": b::METRIC_LABEL,
                                    "{metric.label}"
                                }
                            }
                        }
                    }
                }

                if !spec.features.is_empty() {
                    section {
                        "data-aeon-scope": b::SCOPE,
                        "data-aeon-part": b::FEATURES,
                        for feat in spec.features.iter() {
                            div {
                                "data-aeon-scope": b::SCOPE,
                                "data-aeon-part": b::FEATURE,
                                h3 {
                                    "data-aeon-scope": b::SCOPE,
                                    "data-aeon-part": b::FEATURE_TITLE,
                                    "{feat.title}"
                                }
                                p {
                                    "data-aeon-scope": b::SCOPE,
                                    "data-aeon-part": b::FEATURE_BODY,
                                    "{feat.body}"
                                }
                            }
                        }
                    }
                }

                for section in spec.sections.iter() {
                    section {
                        "data-aeon-scope": b::SCOPE,
                        "data-aeon-part": b::SECTION,
                        "data-aeon-state": section.page_break_before.then_some("page-break"),
                        if !section.eyebrow.is_empty() {
                            p {
                                "data-aeon-scope": b::SCOPE,
                                "data-aeon-part": b::SECTION_EYEBROW,
                                "{section.eyebrow}"
                            }
                        }
                        h2 {
                            "data-aeon-scope": b::SCOPE,
                            "data-aeon-part": b::SECTION_TITLE,
                            "{section.title}"
                        }

                        match &section.body {
                            SectionBody::StepFlow { steps } => rsx! {
                                div {
                                    "data-aeon-scope": b::SCOPE,
                                    "data-aeon-part": b::FLOW,
                                    for (idx, step) in steps.iter().enumerate() {
                                        if idx > 0 {
                                            div {
                                                "data-aeon-scope": b::SCOPE,
                                                "data-aeon-part": b::FLOW_ARROW,
                                                "aria-hidden": "true",
                                                "→"
                                            }
                                        }
                                        div {
                                            "data-aeon-scope": b::SCOPE,
                                            "data-aeon-part": b::FLOW_STEP,
                                            div {
                                                "data-aeon-scope": b::SCOPE,
                                                "data-aeon-part": b::FEATURE_TITLE,
                                                "{step.label}"
                                            }
                                            if let Some(tag) = &step.tag {
                                                code {
                                                    "data-aeon-scope": b::SCOPE,
                                                    "data-aeon-part": b::BADGE,
                                                    "{tag}"
                                                }
                                            }
                                            for line in step.lines.iter() {
                                                div {
                                                    "data-aeon-scope": b::SCOPE,
                                                    "data-aeon-part": b::IO_ROW,
                                                    "{line}"
                                                }
                                            }
                                            if !step.caption.is_empty() {
                                                p {
                                                    "data-aeon-scope": b::SCOPE,
                                                    "data-aeon-part": b::FEATURE_BODY,
                                                    "{step.caption}"
                                                }
                                            }
                                        }
                                    }
                                }
                            },
                            SectionBody::IoDiagram(io) => rsx! {
                                div {
                                    "data-aeon-scope": b::SCOPE,
                                    "data-aeon-part": b::IO_DIAGRAM,
                                    div {
                                        "data-aeon-scope": b::SCOPE,
                                        "data-aeon-part": b::IO_COLUMN,
                                        p {
                                            "data-aeon-scope": b::SCOPE,
                                            "data-aeon-part": b::SECTION_EYEBROW,
                                            "{io.inputs_title}"
                                        }
                                        for item in io.inputs.iter() {
                                            div {
                                                "data-aeon-scope": b::SCOPE,
                                                "data-aeon-part": b::IO_ROW,
                                                strong { "{item.amount}" }
                                                span { "{item.label}" }
                                                for badge in item.badges.iter() {
                                                    span {
                                                        "data-aeon-scope": b::SCOPE,
                                                        "data-aeon-part": b::BADGE,
                                                        "{badge}"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    div {
                                        "data-aeon-scope": b::SCOPE,
                                        "data-aeon-part": b::FLOW_ARROW,
                                        "aria-hidden": "true",
                                        "→"
                                    }
                                    div {
                                        "data-aeon-scope": b::SCOPE,
                                        "data-aeon-part": b::IO_COLUMN,
                                        p {
                                            "data-aeon-scope": b::SCOPE,
                                            "data-aeon-part": b::SECTION_EYEBROW,
                                            "{io.outputs_title}"
                                        }
                                        for item in io.outputs.iter() {
                                            div {
                                                "data-aeon-scope": b::SCOPE,
                                                "data-aeon-part": b::IO_ROW,
                                                strong { "{item.amount}" }
                                                span { "{item.label}" }
                                                for badge in item.badges.iter() {
                                                    span {
                                                        "data-aeon-scope": b::SCOPE,
                                                        "data-aeon-part": b::BADGE,
                                                        "{badge}"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                                if !io.checks.is_empty() {
                                    div {
                                        "data-aeon-scope": b::SCOPE,
                                        "data-aeon-part": b::CHECKS,
                                        for check in io.checks.iter() {
                                            span {
                                                "data-aeon-scope": b::SCOPE,
                                                "data-aeon-part": b::CHECK,
                                                "✓ {check}"
                                            }
                                        }
                                    }
                                }
                            },
                            SectionBody::TimelineColumns { nodes, columns } => rsx! {
                                div {
                                    "data-aeon-scope": b::SCOPE,
                                    "data-aeon-part": b::TIMELINE,
                                    for node in nodes.iter() {
                                        span {
                                            "data-aeon-scope": b::SCOPE,
                                            "data-aeon-part": b::TIMELINE_NODE,
                                            "{node}"
                                        }
                                    }
                                }
                                div {
                                    "data-aeon-scope": b::SCOPE,
                                    "data-aeon-part": b::COLUMNS,
                                    for col in columns.iter() {
                                        div {
                                            "data-aeon-scope": b::SCOPE,
                                            "data-aeon-part": b::COLUMN,
                                            h3 {
                                                "data-aeon-scope": b::SCOPE,
                                                "data-aeon-part": b::FEATURE_TITLE,
                                                "{col.title}"
                                            }
                                            p {
                                                "data-aeon-scope": b::SCOPE,
                                                "data-aeon-part": b::FEATURE_BODY,
                                                "{col.body}"
                                            }
                                        }
                                    }
                                }
                            },
                            SectionBody::StageCards { cards } => rsx! {
                                div {
                                    "data-aeon-scope": b::SCOPE,
                                    "data-aeon-part": b::STAGE_GRID,
                                    for (idx, card) in cards.iter().enumerate() {
                                        if idx > 0 {
                                            div {
                                                "data-aeon-scope": b::SCOPE,
                                                "data-aeon-part": b::FLOW_ARROW,
                                                "aria-hidden": "true",
                                                "→"
                                            }
                                        }
                                        div {
                                            "data-aeon-scope": b::SCOPE,
                                            "data-aeon-part": b::STAGE_CARD,
                                            h3 {
                                                "data-aeon-scope": b::SCOPE,
                                                "data-aeon-part": b::FEATURE_TITLE,
                                                "{card.title}"
                                            }
                                            if !card.badges.is_empty() {
                                                div {
                                                    "data-aeon-scope": b::SCOPE,
                                                    "data-aeon-part": b::CHECKS,
                                                    for badge in card.badges.iter() {
                                                        span {
                                                            "data-aeon-scope": b::SCOPE,
                                                            "data-aeon-part": b::BADGE,
                                                            "{badge}"
                                                        }
                                                    }
                                                }
                                            }
                                            p {
                                                "data-aeon-scope": b::SCOPE,
                                                "data-aeon-part": b::FEATURE_BODY,
                                                "{card.body}"
                                            }
                                        }
                                    }
                                }
                            },
                            SectionBody::UseCaseCatalog { items } => rsx! {
                                div {
                                    "data-aeon-scope": b::SCOPE,
                                    "data-aeon-part": b::USE_CASE_GRID,
                                    for item in items.iter() {
                                        article {
                                            "data-aeon-scope": b::SCOPE,
                                            "data-aeon-part": b::USE_CASE_CARD,
                                            p {
                                                "data-aeon-scope": b::SCOPE,
                                                "data-aeon-part": b::USE_CASE_LABEL,
                                                "{item.use_case}"
                                            }
                                            h3 {
                                                "data-aeon-scope": b::SCOPE,
                                                "data-aeon-part": b::FEATURE_TITLE,
                                                "{item.feature}"
                                            }
                                            p {
                                                "data-aeon-scope": b::SCOPE,
                                                "data-aeon-part": b::FEATURE_BODY,
                                                "{item.summary}"
                                            }
                                            if let Some(outcome) = &item.outcome {
                                                p {
                                                    "data-aeon-scope": b::SCOPE,
                                                    "data-aeon-part": b::USE_CASE_OUTCOME,
                                                    "{outcome}"
                                                }
                                            }
                                            if !item.proof_points.is_empty() {
                                                ul {
                                                    "data-aeon-scope": b::SCOPE,
                                                    "data-aeon-part": b::PROOF_LIST,
                                                    for point in item.proof_points.iter() {
                                                        li {
                                                            "data-aeon-scope": b::SCOPE,
                                                            "data-aeon-part": b::PROOF_ITEM,
                                                            "{point}"
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            },
                            SectionBody::Prose { paragraphs } => rsx! {
                                for para in paragraphs.iter() {
                                    p {
                                        "data-aeon-scope": b::SCOPE,
                                        "data-aeon-part": b::FEATURE_BODY,
                                        "{para}"
                                    }
                                }
                            },
                        }

                        if let Some(note) = &section.note {
                            p {
                                "data-aeon-scope": b::SCOPE,
                                "data-aeon-part": b::NOTE,
                                "{note}"
                            }
                        }
                    }
                }

                Footer {
                    span {
                        "data-aeon-scope": b::SCOPE,
                        "data-aeon-part": b::FOOTER_LEFT,
                        "{spec.footer.left}"
                    }
                    span {
                        "data-aeon-scope": b::SCOPE,
                        "data-aeon-part": b::FOOTER_RIGHT,
                        "{spec.footer.right}"
                    }
                }
            }
        }
    }
}
