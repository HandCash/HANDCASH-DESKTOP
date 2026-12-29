//! `selectors` 0.32 integration: [`AeonSel`] selector implementation, the selector parser
//! (pseudo-class table), and the [`El`] element adapter over the native node arena.

use std::fmt;
use std::sync::Arc;

use cssparser::{CowRcStr, ParseError, Parser as CssParser, SourceLocation, ToCss};
use precomputed_hash::PrecomputedHash;
use selectors::attr::{AttrSelectorOperation, CaseSensitivity, NamespaceConstraint};
use selectors::bloom::BloomFilter;
use selectors::context::MatchingContext;
use selectors::matching::ElementSelectorFlags;
use selectors::parser::SelectorParseErrorKind;
use selectors::OpaqueElement;

use crate::types::{NodeData, NodeKind};

/// Interned-ish string with a precomputed hash (used for every selector string type).
#[derive(Clone, PartialEq, Eq, Hash, Default)]
pub struct Atom(pub Arc<str>, u32);

impl Atom {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Atom {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&*self.0, f)
    }
}

impl<'a> From<&'a str> for Atom {
    fn from(s: &'a str) -> Self {
        let mut h: u32 = 0x811c_9dc5;
        for b in s.bytes() {
            h ^= b as u32;
            h = h.wrapping_mul(0x0100_0193);
        }
        Atom(Arc::from(s), h)
    }
}

impl AsRef<str> for Atom {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl PrecomputedHash for Atom {
    fn precomputed_hash(&self) -> u32 {
        self.1
    }
}

impl ToCss for Atom {
    fn to_css<W: fmt::Write>(&self, dest: &mut W) -> fmt::Result {
        cssparser::serialize_identifier(&self.0, dest)
    }
}

/// Non tree-structural pseudo-classes understood by the native renderer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PseudoClass {
    Hover,
    Active,
    Focus,
    FocusVisible,
    FocusWithin,
    Disabled,
    Enabled,
    Checked,
    Indeterminate,
    PlaceholderShown,
    ReadOnly,
    ReadWrite,
    Required,
    Optional,
    Link,
    AnyLink,
    /// Recognised but never matches in a native window (`:visited`, `:target`, `:lang()`, ...).
    Never,
    /// Recognised and always matches (`:defined`, `:valid`, `:in-range`, ...).
    Always,
}

impl PseudoClass {
    /// Interaction-state pseudo-classes (their result changes without DOM mutation).
    pub fn is_state(self) -> bool {
        matches!(
            self,
            Self::Hover | Self::Active | Self::Focus | Self::FocusVisible | Self::FocusWithin
        )
    }
}

impl ToCss for PseudoClass {
    fn to_css<W: fmt::Write>(&self, dest: &mut W) -> fmt::Result {
        dest.write_str(match self {
            Self::Hover => ":hover",
            Self::Active => ":active",
            Self::Focus => ":focus",
            Self::FocusVisible => ":focus-visible",
            Self::FocusWithin => ":focus-within",
            Self::Disabled => ":disabled",
            Self::Enabled => ":enabled",
            Self::Checked => ":checked",
            Self::Indeterminate => ":indeterminate",
            Self::PlaceholderShown => ":placeholder-shown",
            Self::ReadOnly => ":read-only",
            Self::ReadWrite => ":read-write",
            Self::Required => ":required",
            Self::Optional => ":optional",
            Self::Link => ":link",
            Self::AnyLink => ":any-link",
            Self::Never => ":-aeon-never",
            Self::Always => ":-aeon-always",
        })
    }
}

impl selectors::parser::NonTSPseudoClass for PseudoClass {
    type Impl = AeonSel;
    fn is_active_or_hover(&self) -> bool {
        matches!(self, Self::Active | Self::Hover)
    }
    fn is_user_action_state(&self) -> bool {
        self.is_state()
    }
}

/// Pseudo-elements are parsed so their rules can be recognised and dropped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PseudoElement(pub Atom);

impl ToCss for PseudoElement {
    fn to_css<W: fmt::Write>(&self, dest: &mut W) -> fmt::Result {
        dest.write_str("::")?;
        dest.write_str(&self.0 .0)
    }
}

impl selectors::parser::PseudoElement for PseudoElement {
    type Impl = AeonSel;
    fn accepts_state_pseudo_classes(&self) -> bool {
        true
    }
}

/// The `selectors` implementation marker for aeon-native.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AeonSel;

impl selectors::SelectorImpl for AeonSel {
    type ExtraMatchingData<'a> = ();
    type AttrValue = Atom;
    type Identifier = Atom;
    type LocalName = Atom;
    type NamespaceUrl = Atom;
    type NamespacePrefix = Atom;
    type BorrowedNamespaceUrl = Atom;
    type BorrowedLocalName = Atom;
    type NonTSPseudoClass = PseudoClass;
    type PseudoElement = PseudoElement;
}

pub type SelectorList = selectors::SelectorList<AeonSel>;

/// Selector parser enabling `:is`/`:where`/`:has`/`:nth-child(of S)`.
pub struct SelParser;

impl<'i> selectors::parser::Parser<'i> for SelParser {
    type Impl = AeonSel;
    type Error = SelectorParseErrorKind<'i>;

    fn parse_nth_child_of(&self) -> bool {
        true
    }
    fn parse_is_and_where(&self) -> bool {
        true
    }
    fn parse_has(&self) -> bool {
        true
    }

    fn parse_non_ts_pseudo_class(
        &self,
        location: SourceLocation,
        name: CowRcStr<'i>,
    ) -> Result<PseudoClass, ParseError<'i, Self::Error>> {
        let lower = name.to_ascii_lowercase();
        let pc = match lower.as_str() {
            "hover" => PseudoClass::Hover,
            "active" => PseudoClass::Active,
            "focus" => PseudoClass::Focus,
            "focus-visible" | "-moz-focusring" => PseudoClass::FocusVisible,
            "focus-within" => PseudoClass::FocusWithin,
            "disabled" => PseudoClass::Disabled,
            "enabled" => PseudoClass::Enabled,
            "checked" => PseudoClass::Checked,
            "indeterminate" => PseudoClass::Indeterminate,
            "placeholder-shown" => PseudoClass::PlaceholderShown,
            "read-only" => PseudoClass::ReadOnly,
            "read-write" => PseudoClass::ReadWrite,
            "required" => PseudoClass::Required,
            "optional" => PseudoClass::Optional,
            "link" => PseudoClass::Link,
            "any-link" => PseudoClass::AnyLink,
            "visited" | "target" | "target-within" | "invalid" | "user-invalid" | "autofill"
            | "-webkit-autofill" | "fullscreen" | "modal" | "popover-open" | "open" | "playing"
            | "paused" | "out-of-range" | "local-link" | "picture-in-picture" | "blank"
            | "user-valid" | "-webkit-any-link" | "default" | "host" => PseudoClass::Never,
            "valid" | "in-range" | "defined" | "scope" | "closed" => PseudoClass::Always,
            _ => {
                return Err(location.new_custom_error(
                    SelectorParseErrorKind::UnsupportedPseudoClassOrElement(name),
                ))
            }
        };
        Ok(pc)
    }

    fn parse_non_ts_functional_pseudo_class<'t>(
        &self,
        name: CowRcStr<'i>,
        parser: &mut CssParser<'i, 't>,
        _after_part: bool,
    ) -> Result<PseudoClass, ParseError<'i, Self::Error>> {
        match name.to_ascii_lowercase().as_str() {
            "lang" | "dir" | "state" | "host" | "host-context" | "current" | "past" | "future" => {
                while parser.next().is_ok() {}
                Ok(PseudoClass::Never)
            }
            _ => Err(parser.new_custom_error(
                SelectorParseErrorKind::UnsupportedPseudoClassOrElement(name),
            )),
        }
    }

    fn parse_pseudo_element(
        &self,
        _location: SourceLocation,
        name: CowRcStr<'i>,
    ) -> Result<PseudoElement, ParseError<'i, Self::Error>> {
        Ok(PseudoElement(Atom::from(&*name.to_ascii_lowercase())))
    }

    fn parse_functional_pseudo_element<'t>(
        &self,
        name: CowRcStr<'i>,
        arguments: &mut CssParser<'i, 't>,
    ) -> Result<PseudoElement, ParseError<'i, Self::Error>> {
        while arguments.next().is_ok() {}
        Ok(PseudoElement(Atom::from(&*name.to_ascii_lowercase())))
    }
}

// ---------------------------------------------------------------------------------------------
// Element adapter
// ---------------------------------------------------------------------------------------------

/// Interaction bits propagated to ancestors (CSS `:hover`/`:active` match ancestors too).
pub const ST_HOVER: u8 = 1;
pub const ST_ACTIVE: u8 = 2;
pub const ST_FOCUS: u8 = 4;
pub const ST_FOCUS_WITHIN: u8 = 8;
pub const ST_FOCUS_VISIBLE: u8 = 16;

/// Precomputed per-node structural links (element-only siblings/children) and state bits.
#[derive(Clone, Copy, Default)]
pub struct Meta {
    pub is_el: bool,
    pub parent: Option<u32>,
    pub prev: Option<u32>,
    pub next: Option<u32>,
    pub first_child: Option<u32>,
    pub last_child: Option<u32>,
    pub state: u8,
    /// No element children and no non-whitespace text (`:empty`).
    pub empty: bool,
}

/// Arena view used during selector matching.
pub struct MatchTree<'a> {
    pub nodes: &'a [Option<NodeData>],
    pub meta: Vec<Meta>,
}

fn is_el(node: &NodeData) -> bool {
    matches!(node.kind, NodeKind::Element { .. } | NodeKind::Root)
}

impl<'a> MatchTree<'a> {
    /// Build structural links + interaction state bits for every live node.
    pub fn new(nodes: &'a [Option<NodeData>]) -> Self {
        let mut meta = vec![Meta::default(); nodes.len()];
        for (i, slot) in nodes.iter().enumerate() {
            let Some(node) = slot else { continue };
            if !is_el(node) {
                continue;
            }
            meta[i].is_el = true;
            let mut prev: Option<u32> = None;
            let mut empty = true;
            for c in &node.children {
                let Some(Some(child)) = nodes.get(c.0) else {
                    continue;
                };
                match &child.kind {
                    NodeKind::Text { content } => {
                        if !content.is_empty() {
                            empty = false;
                        }
                    }
                    NodeKind::Element { .. } | NodeKind::Root => {
                        empty = false;
                        let ci = c.0 as u32;
                        meta[c.0].parent = Some(i as u32);
                        meta[c.0].prev = prev;
                        if let Some(p) = prev {
                            meta[p as usize].next = Some(ci);
                        } else {
                            meta[i].first_child = Some(ci);
                        }
                        meta[i].last_child = Some(ci);
                        prev = Some(ci);
                    }
                    NodeKind::Placeholder => {}
                }
            }
            meta[i].empty = empty;
        }
        // Propagate interaction states to ancestors.
        for (i, slot) in nodes.iter().enumerate() {
            let Some(node) = slot else { continue };
            let mut bits = 0u8;
            if node.hovered {
                bits |= ST_HOVER;
            }
            if node.active {
                bits |= ST_ACTIVE;
            }
            if node.focused {
                bits |= ST_FOCUS_WITHIN;
                meta[i].state |= ST_FOCUS;
                if node.focus_visible {
                    meta[i].state |= ST_FOCUS_VISIBLE;
                }
            }
            if bits == 0 {
                continue;
            }
            let mut cur = Some(i);
            let mut guard = 0;
            while let Some(c) = cur {
                meta[c].state |= bits;
                cur = nodes
                    .get(c)
                    .and_then(|n| n.as_ref())
                    .and_then(|n| n.parent)
                    .map(|p| p.0);
                guard += 1;
                if guard > 4096 {
                    break;
                }
            }
        }
        Self { nodes, meta }
    }

    pub fn node(&self, i: usize) -> Option<&'a NodeData> {
        self.nodes.get(i).and_then(|n| n.as_ref())
    }
}

/// `selectors::Element` over a [`MatchTree`] node.
#[derive(Clone, Copy)]
pub struct El<'a, 'b> {
    pub tree: &'b MatchTree<'a>,
    pub idx: usize,
}

impl fmt::Debug for El<'_, '_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "El({})", self.idx)
    }
}

impl<'a, 'b> El<'a, 'b> {
    fn data(&self) -> &'a NodeData {
        self.tree
            .node(self.idx)
            .expect("El always points at a live node")
    }
    fn meta(&self) -> &Meta {
        &self.tree.meta[self.idx]
    }
    fn at(&self, i: Option<u32>) -> Option<Self> {
        i.map(|i| El {
            tree: self.tree,
            idx: i as usize,
        })
    }
    fn local(&self) -> &'a str {
        match &self.data().kind {
            NodeKind::Root => "html",
            NodeKind::Element { tag } => tag,
            _ => "",
        }
    }
    fn flag_attr(&self, name: &str) -> bool {
        self.data().attr(name).is_some_and(|v| v != "false")
    }
    fn is_form_control(&self) -> bool {
        matches!(
            self.local(),
            "button" | "input" | "select" | "textarea" | "option" | "optgroup" | "fieldset"
        )
    }
}

impl selectors::Element for El<'_, '_> {
    type Impl = AeonSel;

    fn opaque(&self) -> OpaqueElement {
        OpaqueElement::new(self.data())
    }
    fn parent_element(&self) -> Option<Self> {
        self.at(self.meta().parent)
    }
    fn parent_node_is_shadow_root(&self) -> bool {
        false
    }
    fn containing_shadow_host(&self) -> Option<Self> {
        None
    }
    fn is_pseudo_element(&self) -> bool {
        false
    }
    fn prev_sibling_element(&self) -> Option<Self> {
        self.at(self.meta().prev)
    }
    fn next_sibling_element(&self) -> Option<Self> {
        self.at(self.meta().next)
    }
    fn first_element_child(&self) -> Option<Self> {
        self.at(self.meta().first_child)
    }
    fn is_html_element_in_html_document(&self) -> bool {
        true
    }
    fn has_local_name(&self, local_name: &Atom) -> bool {
        self.local().eq_ignore_ascii_case(local_name.as_str())
    }
    fn has_namespace(&self, _ns: &Atom) -> bool {
        true
    }
    fn is_same_type(&self, other: &Self) -> bool {
        self.local() == other.local()
    }
    fn attr_matches(
        &self,
        _ns: &NamespaceConstraint<&Atom>,
        local_name: &Atom,
        operation: &AttrSelectorOperation<&Atom>,
    ) -> bool {
        let data = self.data();
        let value = match data.attrs.get(local_name.as_str()) {
            Some(v) => v.as_str(),
            None => {
                // Dioxus may report boolean attributes as "true"/"false"; also allow
                // case-insensitive attribute names.
                match data
                    .attrs
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(local_name.as_str()))
                {
                    Some((_, v)) => v.as_str(),
                    None => return false,
                }
            }
        };
        operation.eval_str(value)
    }
    fn match_non_ts_pseudo_class(
        &self,
        pc: &PseudoClass,
        _context: &mut MatchingContext<'_, AeonSel>,
    ) -> bool {
        let state = self.meta().state;
        let data = self.data();
        match pc {
            PseudoClass::Hover => state & ST_HOVER != 0,
            PseudoClass::Active => state & ST_ACTIVE != 0,
            PseudoClass::Focus => state & ST_FOCUS != 0,
            PseudoClass::FocusVisible => state & ST_FOCUS_VISIBLE != 0,
            PseudoClass::FocusWithin => state & ST_FOCUS_WITHIN != 0,
            PseudoClass::Disabled => data.is_disabled(),
            PseudoClass::Enabled => self.is_form_control() && !self.flag_attr("disabled"),
            PseudoClass::Checked => self.flag_attr("checked") || self.flag_attr("selected"),
            PseudoClass::Indeterminate => self.flag_attr("indeterminate"),
            PseudoClass::PlaceholderShown => {
                matches!(self.local(), "input" | "textarea")
                    && data.attrs.contains_key("placeholder")
                    && data.input_value.is_empty()
                    && data.attr("value").is_none_or(str::is_empty)
            }
            PseudoClass::ReadOnly => !(data.is_text_input() && !self.flag_attr("readonly")),
            PseudoClass::ReadWrite => data.is_text_input() && !self.flag_attr("readonly"),
            PseudoClass::Required => self.flag_attr("required"),
            PseudoClass::Optional => self.is_form_control() && !self.flag_attr("required"),
            PseudoClass::Link | PseudoClass::AnyLink => self.is_link(),
            PseudoClass::Never => false,
            PseudoClass::Always => true,
        }
    }
    fn match_pseudo_element(
        &self,
        _pe: &PseudoElement,
        _context: &mut MatchingContext<'_, AeonSel>,
    ) -> bool {
        false
    }
    fn apply_selector_flags(&self, _flags: ElementSelectorFlags) {}
    fn is_link(&self) -> bool {
        self.local() == "a" && self.data().attrs.contains_key("href")
    }
    fn is_html_slot_element(&self) -> bool {
        false
    }
    fn has_id(&self, id: &Atom, case_sensitivity: CaseSensitivity) -> bool {
        self.data()
            .attr("id")
            .is_some_and(|v| case_sensitivity.eq(v.as_bytes(), id.as_str().as_bytes()))
    }
    fn has_class(&self, name: &Atom, case_sensitivity: CaseSensitivity) -> bool {
        self.data().attr("class").is_some_and(|v| {
            v.split_ascii_whitespace()
                .any(|c| case_sensitivity.eq(c.as_bytes(), name.as_str().as_bytes()))
        })
    }
    fn has_custom_state(&self, _name: &Atom) -> bool {
        false
    }
    fn imported_part(&self, _name: &Atom) -> Option<Atom> {
        None
    }
    fn is_part(&self, _name: &Atom) -> bool {
        false
    }
    fn is_empty(&self) -> bool {
        self.meta().empty
    }
    fn is_root(&self) -> bool {
        matches!(self.data().kind, NodeKind::Root)
    }
    fn add_element_unique_hashes(&self, _filter: &mut BloomFilter) -> bool {
        false
    }
}
