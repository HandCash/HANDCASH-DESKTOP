//! Token-aware rule/declaration parsing with error recovery supplied by cssparser.
use super::select::{SelParser, SelectorList};
use cssparser::*;
use selectors::parser::ParseRelative;
use std::collections::HashMap;

#[derive(Clone, Debug)]
pub struct Declaration {
    pub name: String,
    pub value: String,
    pub important: bool,
}
#[derive(Clone, Debug)]
pub struct Rule {
    pub selectors: SelectorList,
    pub declarations: Vec<Declaration>,
    pub conditions: Vec<(String, String)>,
}
#[derive(Clone, Debug)]
pub struct KeyframeBlock {
    pub offsets: Vec<f32>,
    pub declarations: Vec<Declaration>,
}
#[derive(Default)]
pub struct Sheet {
    pub rules: Vec<Rule>,
    pub keyframes: HashMap<String, Vec<KeyframeBlock>>,
    pub errors: usize,
}
struct Declarations;
impl<'i> DeclarationParser<'i> for Declarations {
    type Declaration = Declaration;
    type Error = ();
    fn parse_value<'t>(
        &mut self,
        name: CowRcStr<'i>,
        p: &mut Parser<'i, 't>,
        _: &ParserState,
    ) -> Result<Declaration, ParseError<'i, ()>> {
        let start = p.position();
        let mut important_at = None;
        while let Ok(token) = p.next_including_whitespace_and_comments() {
            if matches!(token, Token::Delim('!')) {
                important_at = Some(p.position());
            }
        }
        let raw = p.slice_from(start).trim();
        let important = important_at.is_some()
            && raw
                .rsplit_once('!')
                .is_some_and(|(_, tail)| tail.trim().eq_ignore_ascii_case("important"));
        let value = if important {
            raw.rsplit_once('!').unwrap().0.trim()
        } else {
            raw
        };
        Ok(Declaration {
            name: if name.starts_with("--") {
                name.to_string()
            } else {
                name.to_ascii_lowercase()
            },
            value: value.to_owned(),
            important,
        })
    }
}
impl<'i> AtRuleParser<'i> for Declarations {
    type Prelude = ();
    type AtRule = Declaration;
    type Error = ();
}
impl<'i> QualifiedRuleParser<'i> for Declarations {
    type Prelude = ();
    type QualifiedRule = Declaration;
    type Error = ();
}
impl<'i> RuleBodyItemParser<'i, Declaration, ()> for Declarations {
    fn parse_declarations(&self) -> bool {
        true
    }
    fn parse_qualified(&self) -> bool {
        false
    }
}
pub fn declarations(raw: &str) -> Vec<Declaration> {
    let mut input = ParserInput::new(raw);
    let mut p = Parser::new(&mut input);
    RuleBodyParser::new(&mut p, &mut Declarations)
        .filter_map(Result::ok)
        .collect()
}
struct Rules;
impl<'i> QualifiedRuleParser<'i> for Rules {
    type Prelude = SelectorList;
    type QualifiedRule = Sheet;
    type Error = ();
    fn parse_prelude<'t>(
        &mut self,
        p: &mut Parser<'i, 't>,
    ) -> Result<SelectorList, ParseError<'i, ()>> {
        SelectorList::parse(&SelParser, p, ParseRelative::No).map_err(|_| p.new_custom_error(()))
    }
    fn parse_block<'t>(
        &mut self,
        selectors: SelectorList,
        _: &ParserState,
        p: &mut Parser<'i, 't>,
    ) -> Result<Sheet, ParseError<'i, ()>> {
        let start = p.position();
        while p.next_including_whitespace_and_comments().is_ok() {}
        Ok(Sheet {
            rules: vec![Rule {
                selectors,
                declarations: declarations(p.slice_from(start)),
                conditions: vec![],
            }],
            keyframes: HashMap::new(),
            errors: 0,
        })
    }
}
struct KeyframeRules;
impl<'i> QualifiedRuleParser<'i> for KeyframeRules {
    type Prelude = Vec<f32>;
    type QualifiedRule = KeyframeBlock;
    type Error = ();
    fn parse_prelude<'t>(
        &mut self,
        p: &mut Parser<'i, 't>,
    ) -> Result<Vec<f32>, ParseError<'i, ()>> {
        let start = p.position();
        while p.next_including_whitespace_and_comments().is_ok() {}
        let raw = p.slice_from(start);
        let mut offsets = Vec::new();
        for part in raw.split(',') {
            let tok = part.trim().to_ascii_lowercase();
            if tok == "from" {
                offsets.push(0.0);
            } else if tok == "to" {
                offsets.push(1.0);
            } else if let Some(num) = tok.strip_suffix('%') {
                if let Ok(v) = num.trim().parse::<f32>() {
                    if v.is_finite() {
                        offsets.push((v / 100.0).clamp(0.0, 1.0));
                    }
                }
            }
        }
        if offsets.is_empty() {
            Err(p.new_custom_error(()))
        } else {
            Ok(offsets)
        }
    }
    fn parse_block<'t>(
        &mut self,
        offsets: Vec<f32>,
        _: &ParserState,
        p: &mut Parser<'i, 't>,
    ) -> Result<KeyframeBlock, ParseError<'i, ()>> {
        let start = p.position();
        while p.next_including_whitespace_and_comments().is_ok() {}
        Ok(KeyframeBlock {
            offsets,
            declarations: declarations(p.slice_from(start)),
        })
    }
}
impl<'i> AtRuleParser<'i> for KeyframeRules {
    type Prelude = ();
    type AtRule = KeyframeBlock;
    type Error = ();
}
impl<'i> AtRuleParser<'i> for Rules {
    type Prelude = (String, String);
    type AtRule = Sheet;
    type Error = ();
    fn parse_prelude<'t>(
        &mut self,
        name: CowRcStr<'i>,
        p: &mut Parser<'i, 't>,
    ) -> Result<Self::Prelude, ParseError<'i, ()>> {
        let start = p.position();
        while p.next_including_whitespace_and_comments().is_ok() {}
        Ok((
            name.to_ascii_lowercase(),
            p.slice_from(start).trim().to_owned(),
        ))
    }
    fn rule_without_block(&mut self, _: Self::Prelude, _: &ParserState) -> Result<Sheet, ()> {
        Ok(Sheet::default())
    }
    fn parse_block<'t>(
        &mut self,
        (name, condition): Self::Prelude,
        _: &ParserState,
        p: &mut Parser<'i, 't>,
    ) -> Result<Sheet, ParseError<'i, ()>> {
        if matches!(name.as_str(), "keyframes" | "-webkit-keyframes") {
            let mut blocks = Vec::new();
            for item in StyleSheetParser::new(p, &mut KeyframeRules).flatten() {
                blocks.push(item);
            }
            let mut sheet = Sheet::default();
            let kf_name = condition.trim().trim_matches(|c: char| c == '"' || c as u32 == 39).to_owned();
            if !kf_name.is_empty() && !blocks.is_empty() {
                sheet.keyframes.insert(kf_name, blocks);
            }
            return Ok(sheet);
        }
        if !matches!(name.as_str(), "media" | "container" | "supports" | "layer") {
            while p.next_including_whitespace_and_comments().is_ok() {}
            return Ok(Sheet::default());
        }
        let mut sheet = parse_rules(p);
        if name != "layer" {
            for rule in &mut sheet.rules {
                rule.conditions.push((name.clone(), condition.clone()));
            }
        }
        Ok(sheet)
    }
}
fn parse_rules<'i, 't>(p: &mut Parser<'i, 't>) -> Sheet {
    let mut sheet = Sheet::default();
    for result in StyleSheetParser::new(p, &mut Rules) {
        match result {
            Ok(mut parsed) => {
                sheet.rules.append(&mut parsed.rules);
                sheet.keyframes.extend(parsed.keyframes);
                sheet.errors += parsed.errors;
            }
            Err(_) => sheet.errors += 1,
        }
    }
    sheet
}
pub fn parse(raw: &str) -> Sheet {
    let mut input = ParserInput::new(raw);
    parse_rules(&mut Parser::new(&mut input))
}
