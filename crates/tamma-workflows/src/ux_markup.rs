//! What a plain HTML/CSS project's cited files actually declare: the class, id and element
//! names its markup and selectors use, and which properties each selector sets. The UX design
//! check uses these to ground a brief when the project has no component files and no design
//! tokens.
//!
//! Everything here is a single linear pass over the file with fixed caps, so a large or hostile
//! file costs time and memory in proportion to its size. Anything the scanners cannot read
//! grounds nothing.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

const MAX_RULES_PER_FILE: usize = 4096;
const MAX_SELECTORS_PER_FILE: usize = 8192;
const MAX_DECLARATIONS_PER_FILE: usize = 16384;
const MAX_TAGS_PER_FILE: usize = 16384;
/// How deep `:is(:not(…))` arguments are read for names.
const MAX_SELECTOR_DEPTH: usize = 4;

/// Elements that are document plumbing, not parts of the interface.
const NON_UI_ELEMENTS: &[&str] = &[
    "html", "head", "meta", "link", "title", "script", "style", "base", "noscript", "template",
];
/// Elements whose content is text, not markup.
const RAW_TEXT_ELEMENTS: &[&str] = &["script", "style", "textarea", "title", "xmp"];
/// Pseudo-classes whose arguments are selectors; every other argument (`:nth-child(odd)`,
/// `:lang(en)`, `:dir(rtl)`) names nothing.
const SELECTOR_ARGUMENT_PSEUDOS: &[&str] = &[
    "is",
    "where",
    "not",
    "has",
    "matches",
    "-webkit-any",
    "-moz-any",
];

fn extension(path: &str) -> String {
    Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

pub(crate) fn markup_file(path: &str) -> bool {
    matches!(extension(path).as_str(), "html" | "htm" | "xhtml")
}

pub(crate) fn style_file(path: &str) -> bool {
    matches!(extension(path).as_str(), "css" | "scss" | "less")
}

pub(crate) fn collapse_whitespace(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn without_bom(content: &str) -> &str {
    content.strip_prefix('\u{feff}').unwrap_or(content)
}

fn starts_with_at(chars: &[char], at: usize, needle: &str, ignore_case: bool) -> bool {
    let mut rest = chars.get(at..).unwrap_or_default().iter();
    needle.chars().all(|expected| {
        rest.next().is_some_and(|&actual| {
            if ignore_case {
                actual.eq_ignore_ascii_case(&expected)
            } else {
                actual == expected
            }
        })
    })
}

fn find_from(chars: &[char], from: usize, needle: &str, ignore_case: bool) -> Option<usize> {
    (from..chars.len()).find(|&index| starts_with_at(chars, index, needle, ignore_case))
}

/// The index just past a CSS string starting at `at` (a quote). A string ends at its closing
/// quote, an unescaped newline or the end of the text.
fn string_end(chars: &[char], at: usize) -> usize {
    let quote = chars[at];
    let mut index = at + 1;
    while index < chars.len() {
        match chars[index] {
            '\\' => index += 2,
            '\n' => return index,
            ch if ch == quote => return index + 1,
            _ => index += 1,
        }
    }
    chars.len()
}

/// The index just past the bracket that closes the `(` or `[` opened at `at`, and whether it
/// closed. Strings, escapes and nested groups are skipped over; a closer that does not match
/// the innermost open bracket is ignored.
fn group_end(chars: &[char], at: usize) -> (usize, bool) {
    let mut open: Vec<char> = Vec::new();
    let mut index = at;
    while index < chars.len() {
        let ch = chars[index];
        index += 1;
        match ch {
            '\\' => index += 1,
            '"' | '\'' => index = string_end(chars, index - 1),
            '(' | '[' => open.push(ch),
            ')' | ']' => {
                let opener = if ch == ')' { '(' } else { '[' };
                if open.last() == Some(&opener) {
                    open.pop();
                    if open.is_empty() {
                        return (index, true);
                    }
                }
            }
            _ => {}
        }
    }
    (chars.len(), false)
}

/// Splits a selector list on its top-level commas only.
fn split_top_level(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut parts = Vec::new();
    let mut start = 0;
    let mut index = 0;
    while index < chars.len() {
        match chars[index] {
            '\\' => index += 2,
            '"' | '\'' => index = string_end(&chars, index),
            '(' | '[' => index = group_end(&chars, index).0,
            ',' => {
                parts.push(chars[start..index].iter().collect::<String>());
                index += 1;
                start = index;
            }
            _ => index += 1,
        }
    }
    parts.push(chars[start.min(chars.len())..].iter().collect::<String>());
    parts
        .into_iter()
        .map(|part| collapse_whitespace(&part))
        .filter(|part| !part.is_empty())
        .collect()
}

fn ident_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || !ch.is_ascii()
}

fn ident_start(chars: &[char], at: usize) -> bool {
    match chars.get(at) {
        Some(&ch) if ch.is_ascii_alphabetic() || ch == '_' || !ch.is_ascii() => true,
        Some('\\') => chars.get(at + 1).is_some_and(|&ch| ch != '\n'),
        Some('-') => chars
            .get(at + 1)
            .is_some_and(|&ch| ch.is_ascii_alphabetic() || ch == '_' || ch == '-' || ch == '\\'),
        _ => false,
    }
}

/// Reads a CSS identifier at `at`, decoding escapes (`md\:grid` is `md:grid`, `\31 0` is
/// `10`). Returns the decoded name and the index just past it.
fn read_ident(chars: &[char], at: usize) -> (String, usize) {
    let mut name = String::new();
    let mut index = at;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '\\' {
            let Some(&next) = chars.get(index + 1) else {
                break;
            };
            if next == '\n' {
                break;
            }
            if next.is_ascii_hexdigit() {
                let mut end = index + 1;
                while end < chars.len() && end < index + 7 && chars[end].is_ascii_hexdigit() {
                    end += 1;
                }
                let hex: String = chars[index + 1..end].iter().collect();
                let decoded = u32::from_str_radix(&hex, 16)
                    .ok()
                    .and_then(char::from_u32)
                    .filter(|&ch| ch != '\0')
                    .unwrap_or('\u{fffd}');
                name.push(decoded);
                index = end;
                if chars.get(index).is_some_and(|ch| ch.is_whitespace()) {
                    index += 1;
                }
            } else {
                name.push(next);
                index += 2;
            }
        } else if ident_char(ch) {
            name.push(ch);
            index += 1;
        } else {
            break;
        }
    }
    (name, index)
}

#[derive(Default)]
struct SelectorNames {
    classes: Vec<String>,
    ids: Vec<String>,
    elements: Vec<String>,
}

/// Writes a canonical form of one selector to `out` (whitespace collapsed, no spaces around
/// combinators, element and pseudo names lowercase) and collects the classes, ids and element
/// names it selects. Attribute selectors and the arguments of non-selector pseudo-classes are
/// copied but name nothing.
fn scan_selector(chars: &[char], depth: usize, out: &mut String, names: &mut SelectorNames) {
    let mut index = 0;
    let mut space = false;
    while index < chars.len() {
        let ch = chars[index];
        if ch.is_whitespace() {
            space = true;
            index += 1;
            continue;
        }
        if matches!(ch, '>' | '+' | '~' | ',') {
            out.push(ch);
            space = false;
            index += 1;
            continue;
        }
        if space && !out.is_empty() && !out.ends_with(['>', '+', '~', ',', '(']) {
            out.push(' ');
        }
        space = false;
        match ch {
            '[' => {
                let (end, _) = group_end(chars, index);
                out.extend(&chars[index..end]);
                index = end;
            }
            '"' | '\'' => {
                let end = string_end(chars, index);
                out.extend(&chars[index..end]);
                index = end;
            }
            '.' | '#' if ident_start(chars, index + 1) => {
                let (name, end) = read_ident(chars, index + 1);
                out.extend(&chars[index..end]);
                if ch == '.' {
                    names.classes.push(name);
                } else {
                    names.ids.push(name);
                }
                index = end;
            }
            ':' => {
                let mut end = index + 1;
                if chars.get(end) == Some(&':') {
                    end += 1;
                }
                out.extend(&chars[index..end]);
                let (pseudo, after) = read_ident(chars, end);
                let pseudo = pseudo.to_ascii_lowercase();
                out.push_str(&pseudo);
                index = after;
                if chars.get(index) == Some(&'(') {
                    let (close, closed) = group_end(chars, index);
                    let inner_end = if closed { close - 1 } else { close };
                    let inner = &chars[index + 1..inner_end.max(index + 1)];
                    out.push('(');
                    if SELECTOR_ARGUMENT_PSEUDOS.contains(&pseudo.as_str())
                        && depth < MAX_SELECTOR_DEPTH
                    {
                        scan_selector(inner, depth + 1, out, names);
                    } else {
                        out.push_str(&collapse_whitespace(&inner.iter().collect::<String>()));
                    }
                    if closed {
                        out.push(')');
                    }
                    index = close;
                }
            }
            _ if ident_start(chars, index) => {
                let (name, end) = read_ident(chars, index);
                let name = name.to_lowercase();
                out.push_str(&name);
                names.elements.push(name);
                index = end;
            }
            _ => {
                out.push(ch);
                index += 1;
            }
        }
    }
}

fn canonical_selector(selector: &str, names: &mut SelectorNames) -> String {
    let chars: Vec<char> = selector.chars().collect();
    let mut out = String::new();
    scan_selector(&chars, 0, &mut out, names);
    out
}

#[derive(Default)]
struct Rule {
    /// Lowercase standard property → the values declared for it.
    declarations: HashMap<String, BTreeSet<String>>,
}

#[derive(Default)]
struct Stylesheet {
    rules: Vec<Rule>,
    /// Canonical selector → the rules it heads.
    by_selector: HashMap<String, Vec<usize>>,
}

enum Block {
    Rule(usize),
    /// `@media`, `@supports`, `@layer`…: its children are rules.
    Group,
    Keyframes,
    /// A keyframe step, a block past the caps, or anything inside one of them.
    Ignored,
}

/// `keyframes`, or a vendor form such as `-webkit-keyframes`.
fn keyframes_keyword(keyword: &str) -> bool {
    keyword == "keyframes"
        || keyword
            .strip_prefix('-')
            .and_then(|rest| rest.split_once('-'))
            .is_some_and(|(vendor, rest)| {
                !vendor.is_empty()
                    && vendor.chars().all(|ch| ch.is_ascii_alphanumeric())
                    && rest == "keyframes"
            })
}

fn ends_with_url_function(buffer: &str) -> bool {
    let Some(start) = buffer.len().checked_sub(3) else {
        return false;
    };
    buffer
        .get(start..)
        .is_some_and(|tail| tail.eq_ignore_ascii_case("url"))
        && buffer[..start]
            .chars()
            .next_back()
            .is_none_or(|ch| !ident_char(ch))
}

/// The index just past an unquoted or quoted `url(…)` argument opened at `at`.
fn url_end(chars: &[char], at: usize) -> usize {
    let mut index = at + 1;
    while index < chars.len() {
        match chars[index] {
            '\\' => index += 2,
            '"' | '\'' => index = string_end(chars, index),
            ')' => return index + 1,
            _ => index += 1,
        }
    }
    chars.len()
}

#[derive(Default)]
struct StyleCaps {
    selectors: usize,
    declarations: usize,
}

impl Stylesheet {
    /// Reads one stylesheet in a single pass. Strings, `url(…)` and escapes are kept whole so
    /// braces and comment markers inside them change nothing; `/* … */` comments (to the end
    /// of the text when unterminated) and, for SCSS and Less, `//` line comments are dropped.
    fn parse(content: &str, line_comments: bool, names: &mut MarkupNames<'_>) -> Self {
        let mut sheet = Self::default();
        let mut caps = StyleCaps::default();
        sheet.parse_into(content, line_comments, &mut caps, names);
        sheet
    }

    /// Adds one stylesheet's rules to this one, within the shared `caps`. `\r\n`, `\r` and
    /// form feeds are read as newlines, as CSS does, so strings, escapes and `//` comments end
    /// where they should.
    fn parse_into(
        &mut self,
        content: &str,
        line_comments: bool,
        caps: &mut StyleCaps,
        names: &mut MarkupNames<'_>,
    ) {
        let content = without_bom(content)
            .replace("\r\n", "\n")
            .replace(['\r', '\x0c'], "\n");
        let chars: Vec<char> = content.chars().collect();
        let sheet = self;
        let mut stack: Vec<Block> = Vec::new();
        let mut buffer = String::new();
        let mut index = 0;
        while index < chars.len() {
            let ch = chars[index];
            match ch {
                '/' if chars.get(index + 1) == Some(&'*') => {
                    index = find_from(&chars, index + 2, "*/", false)
                        .map_or(chars.len(), |end| end + 2);
                    buffer.push(' ');
                }
                '/' if line_comments && chars.get(index + 1) == Some(&'/') => {
                    index = find_from(&chars, index, "\n", false).unwrap_or(chars.len());
                }
                '"' | '\'' => {
                    let end = string_end(&chars, index);
                    buffer.extend(&chars[index..end]);
                    index = end;
                }
                '\\' => {
                    let end = (index + 2).min(chars.len());
                    buffer.extend(&chars[index..end]);
                    index = end;
                }
                '(' if ends_with_url_function(&buffer) => {
                    let end = url_end(&chars, index);
                    buffer.extend(&chars[index..end]);
                    index = end;
                }
                '{' => {
                    let prelude = collapse_whitespace(&buffer);
                    buffer.clear();
                    let block = sheet.open_block(&prelude, stack.last(), caps, names);
                    stack.push(block);
                    index += 1;
                }
                ';' => {
                    sheet.declare(&buffer, stack.last(), caps);
                    buffer.clear();
                    index += 1;
                }
                '}' => {
                    sheet.declare(&buffer, stack.last(), caps);
                    buffer.clear();
                    stack.pop();
                    index += 1;
                }
                _ => {
                    buffer.push(ch);
                    index += 1;
                }
            }
        }
    }

    fn open_block(
        &mut self,
        prelude: &str,
        parent: Option<&Block>,
        caps: &mut StyleCaps,
        names: &mut MarkupNames<'_>,
    ) -> Block {
        if matches!(parent, Some(Block::Keyframes | Block::Ignored)) {
            return Block::Ignored;
        }
        if let Some(at_rule) = prelude.strip_prefix('@') {
            let keyword: String = at_rule
                .chars()
                .take_while(|&ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
                .collect::<String>()
                .to_ascii_lowercase();
            return if keyframes_keyword(&keyword) {
                Block::Keyframes
            } else {
                Block::Group
            };
        }
        if self.rules.len() >= MAX_RULES_PER_FILE || caps.selectors >= MAX_SELECTORS_PER_FILE {
            return Block::Ignored;
        }
        let rule = self.rules.len();
        self.rules.push(Rule::default());
        for selector in split_top_level(prelude) {
            if caps.selectors >= MAX_SELECTORS_PER_FILE {
                break;
            }
            caps.selectors += 1;
            let mut found = SelectorNames::default();
            let canonical = canonical_selector(&selector, &mut found);
            names.add_selector_names(found);
            self.by_selector.entry(canonical).or_default().push(rule);
        }
        Block::Rule(rule)
    }

    fn declare(&mut self, text: &str, block: Option<&Block>, caps: &mut StyleCaps) {
        let Some(Block::Rule(rule)) = block else {
            return;
        };
        if caps.declarations >= MAX_DECLARATIONS_PER_FILE {
            return;
        }
        let Some((property, value)) = text.split_once(':') else {
            return;
        };
        let property = property.trim().to_ascii_lowercase();
        let value = collapse_whitespace(value);
        // Custom properties are design tokens, read case-sensitively by name elsewhere.
        if property.is_empty()
            || property.starts_with("--")
            || value.is_empty()
            || !property
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
        {
            return;
        }
        caps.declarations += 1;
        self.rules[*rule]
            .declarations
            .entry(property)
            .or_default()
            .insert(value);
    }
}

/// Splits a brief's token name into a selector and a property: `body background`,
/// `body/background`, `body / background` or `body { background }`.
fn split_token_name(name: &str) -> Option<(&str, &str)> {
    let name = name.trim();
    let (selector, property) = if let Some(inner) = name.strip_suffix('}') {
        inner.rsplit_once('{')?
    } else if let Some(pair) = name.rsplit_once('/') {
        pair
    } else {
        name.rsplit_once(' ')?
    };
    let (selector, property) = (selector.trim(), property.trim());
    (!selector.is_empty() && !property.is_empty()).then_some((selector, property))
}

/// The last class of a component name that selects more than one name (`td.num`, `.grid
/// .num`, `#rows td.num`): the one class a component name may be. `None` for a single name or
/// a compound with no class.
pub(crate) fn compound_class(name: &str) -> Option<String> {
    let mut names = SelectorNames::default();
    canonical_selector(name, &mut names);
    let count = names.classes.len() + names.ids.len() + names.elements.len();
    if count < 2 {
        return None;
    }
    names.classes.pop()
}

/// The class, id and element names, and the stylesheets, of the cited markup and style files.
#[derive(Default)]
pub(crate) struct CitedMarkup {
    classes: BTreeSet<String>,
    ids: BTreeSet<String>,
    /// Lowercase: element names are case-insensitive.
    elements: BTreeSet<String>,
    sheets: Vec<Stylesheet>,
}

impl CitedMarkup {
    pub(crate) fn from_files<'a>(files: impl IntoIterator<Item = (&'a str, &'a str)>) -> Self {
        let mut markup = Self::default();
        for (path, content) in files {
            if style_file(path) {
                let line_comments = extension(path) != "css";
                let sheet = Stylesheet::parse(content, line_comments, &mut markup.names());
                markup.sheets.push(sheet);
            } else if markup_file(path) {
                markup.scan_html(content, extension(path) == "xhtml");
            }
        }
        markup
    }

    fn names(&mut self) -> MarkupNames<'_> {
        MarkupNames {
            classes: &mut self.classes,
            ids: &mut self.ids,
            elements: &mut self.elements,
        }
    }

    /// Reads the tag names and `class`/`id` attributes of real open tags. Comments,
    /// declarations, closing tags, XHTML `CDATA` sections and the text of raw-text elements are
    /// skipped; the content of every `<style>` block goes to one stylesheet with one set of caps.
    fn scan_html(&mut self, content: &str, xhtml: bool) {
        let chars: Vec<char> = without_bom(content).chars().collect();
        let mut styles = Stylesheet::default();
        let mut style_caps = StyleCaps::default();
        let mut index = 0;
        let mut tags = 0usize;
        while index < chars.len() {
            if chars[index] != '<' {
                index += 1;
                continue;
            }
            if starts_with_at(&chars, index, "<!--", false) {
                index =
                    find_from(&chars, index + 4, "-->", false).map_or(chars.len(), |end| end + 3);
                continue;
            }
            if xhtml && starts_with_at(&chars, index, "<![CDATA[", false) {
                index =
                    find_from(&chars, index + 9, "]]>", false).map_or(chars.len(), |end| end + 3);
                continue;
            }
            let next = chars.get(index + 1).copied().unwrap_or(' ');
            if matches!(next, '!' | '?' | '/') {
                index = find_from(&chars, index + 1, ">", false).map_or(chars.len(), |end| end + 1);
                continue;
            }
            if !next.is_ascii_alphabetic() {
                index += 1;
                continue;
            }
            let mut end = index + 1;
            while end < chars.len()
                && (chars[end].is_ascii_alphanumeric() || matches!(chars[end], '-' | ':' | '_'))
            {
                end += 1;
            }
            // A tag name ends at whitespace, `>` or `/`; anything else (`<alice@example.com>`)
            // is text.
            if !chars
                .get(end)
                .is_some_and(|&ch| ch.is_whitespace() || ch == '>' || ch == '/')
            {
                index += 1;
                continue;
            }
            tags += 1;
            if tags > MAX_TAGS_PER_FILE {
                break;
            }
            let tag: String = chars[index + 1..end]
                .iter()
                .collect::<String>()
                .to_ascii_lowercase();
            // A tag left open at the end of the file grounds nothing.
            let Some((after, class, id)) = read_attributes(&chars, end) else {
                break;
            };
            if !NON_UI_ELEMENTS.contains(&tag.as_str()) {
                self.elements.insert(tag.clone());
                if let Some(class) = class {
                    self.classes
                        .extend(class.split_whitespace().map(str::to_owned));
                }
                if let Some(id) = id.filter(|id| !id.is_empty()) {
                    self.ids.insert(id);
                }
            }
            index = after;
            if RAW_TEXT_ELEMENTS.contains(&tag.as_str()) {
                let close = end_tag(&chars, index, &tag).unwrap_or(chars.len());
                if tag == "style" {
                    let css: String = chars[index..close].iter().collect();
                    styles.parse_into(&css, false, &mut style_caps, &mut self.names());
                }
                index = find_from(&chars, close, ">", false).map_or(chars.len(), |end| end + 1);
            }
        }
        if !styles.rules.is_empty() {
            self.sheets.push(styles);
        }
    }

    /// `card`, `.card` (a class only), `#rows` (an id only) or `del` (any of the three).
    pub(crate) fn has_component(&self, name: &str) -> bool {
        if let Some(class) = name.strip_prefix('.') {
            return self.classes.contains(class);
        }
        if let Some(id) = name.strip_prefix('#') {
            return self.ids.contains(id);
        }
        self.classes.contains(name)
            || self.ids.contains(name)
            || self.elements.contains(&name.to_lowercase())
    }

    /// Up to `max` distinct names that pass `keep`, classes and ids before element names.
    pub(crate) fn examples(&self, max: usize, keep: impl Fn(&str) -> bool) -> Vec<String> {
        let mut seen = BTreeSet::new();
        self.classes
            .iter()
            .chain(self.ids.iter())
            .chain(self.elements.iter())
            .filter(|name| keep(name) && seen.insert(name.as_str()))
            .take(max)
            .cloned()
            .collect()
    }

    /// The values a cited stylesheet declares for a `selector property` token name, or `None`
    /// when no cited rule with exactly that selector sets that property. A selector list
    /// (`select, input, button padding`) is grounded when every selector in it sets the
    /// property, with the values they all share.
    pub(crate) fn declared_values(&self, token: &str) -> Option<BTreeSet<String>> {
        let (selector, property) = split_token_name(token)?;
        let property = property.to_ascii_lowercase();
        if property.starts_with("--") {
            return None;
        }
        let mut shared: Option<BTreeSet<String>> = None;
        for part in split_top_level(selector) {
            let values = self.values_for(&part, &property)?;
            shared = Some(match shared {
                None => values,
                Some(before) => before.intersection(&values).cloned().collect(),
            });
        }
        shared
    }

    /// For a `selector property` token that no cited rule grounds, whose one selector heads
    /// cited rules that set properties: the selector and property as written and the properties
    /// those rules set, sorted (`.tools .sep size` → `.tools .sep`, `size`, [`background`,
    /// `height`, `width`]). `None` when no cited rule with a declaration is headed by that
    /// selector (a selector list never is: each rule is filed under each of its selectors).
    pub(crate) fn other_properties(&self, token: &str) -> Option<(String, String, Vec<String>)> {
        let (selector, property) = split_token_name(token)?;
        let canonical = canonical_selector(selector, &mut SelectorNames::default());
        let mut set = BTreeSet::new();
        for sheet in &self.sheets {
            for &rule in sheet.by_selector.get(&canonical).into_iter().flatten() {
                set.extend(sheet.rules[rule].declarations.keys().cloned());
            }
        }
        (!set.is_empty()).then(|| {
            (
                selector.to_owned(),
                property.to_owned(),
                set.into_iter().collect(),
            )
        })
    }

    /// The cited stylesheets' selectors that select class `class`, canonical and sorted.
    pub(crate) fn selectors_with_class(&self, class: &str) -> Vec<String> {
        let mut found = BTreeSet::new();
        for sheet in &self.sheets {
            for selector in sheet.by_selector.keys() {
                let mut names = SelectorNames::default();
                canonical_selector(selector, &mut names);
                if names.classes.iter().any(|c| c == class) {
                    found.insert(selector.clone());
                }
            }
        }
        found.into_iter().collect()
    }

    /// The values the cited stylesheets declare for `property` on one `selector`.
    fn values_for(&self, selector: &str, property: &str) -> Option<BTreeSet<String>> {
        let canonical = canonical_selector(selector, &mut SelectorNames::default());
        let mut values: Option<BTreeSet<String>> = None;
        for sheet in &self.sheets {
            for &rule in sheet.by_selector.get(&canonical).into_iter().flatten() {
                if let Some(declared) = sheet.rules[rule].declarations.get(property) {
                    values
                        .get_or_insert_with(BTreeSet::new)
                        .extend(declared.iter().cloned());
                }
            }
        }
        values
    }
}

/// The name sets a stylesheet adds to.
struct MarkupNames<'a> {
    classes: &'a mut BTreeSet<String>,
    ids: &'a mut BTreeSet<String>,
    elements: &'a mut BTreeSet<String>,
}

impl MarkupNames<'_> {
    fn add_selector_names(&mut self, found: SelectorNames) {
        self.classes.extend(found.classes);
        self.ids.extend(found.ids);
        self.elements.extend(
            found
                .elements
                .into_iter()
                .filter(|name| !NON_UI_ELEMENTS.contains(&name.as_str())),
        );
    }
}

/// Where the end tag of raw-text element `tag` starts: `</tag` followed by whitespace, `>`,
/// `/` or the end of the text, in any case. `</scripture>` does not end a `<script>`.
fn end_tag(chars: &[char], from: usize, tag: &str) -> Option<usize> {
    let opening = format!("</{tag}");
    let length = opening.chars().count();
    let mut index = from;
    while let Some(start) = find_from(chars, index, &opening, true) {
        let after = chars.get(start + length);
        if after.is_none_or(|&ch| ch.is_whitespace() || ch == '>' || ch == '/') {
            return Some(start);
        }
        index = start + 1;
    }
    None
}

/// Reads attributes from just after a tag name to just past the tag's `>`. Returns that index
/// and the first `class` and `id` values, or `None` when the tag never closes. Values are taken
/// whole: an id is never split.
fn read_attributes(chars: &[char], from: usize) -> Option<(usize, Option<String>, Option<String>)> {
    let mut class = None;
    let mut id = None;
    let mut index = from;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '>' {
            return Some((index + 1, class, id));
        }
        if ch.is_whitespace() || ch == '/' {
            index += 1;
            continue;
        }
        let start = index;
        while index < chars.len()
            && !chars[index].is_whitespace()
            && !matches!(chars[index], '=' | '>' | '/')
        {
            index += 1;
        }
        if index == start {
            // A stray `=`: skip it.
            index += 1;
            continue;
        }
        let name: String = chars[start..index]
            .iter()
            .collect::<String>()
            .to_ascii_lowercase();
        while index < chars.len() && chars[index].is_whitespace() {
            index += 1;
        }
        let mut value = None;
        if chars.get(index) == Some(&'=') {
            index += 1;
            while index < chars.len() && chars[index].is_whitespace() {
                index += 1;
            }
            match chars.get(index) {
                Some(&quote) if quote == '"' || quote == '\'' => {
                    let close = (index + 1..chars.len())
                        .find(|&at| chars[at] == quote)
                        .unwrap_or(chars.len());
                    value = Some(chars[index + 1..close].iter().collect::<String>());
                    index = (close + 1).min(chars.len());
                }
                _ => {
                    let start = index;
                    while index < chars.len()
                        && !chars[index].is_whitespace()
                        && chars[index] != '>'
                    {
                        index += 1;
                    }
                    value = Some(chars[start..index].iter().collect::<String>());
                }
            }
        }
        // The first of a repeated attribute wins, as in HTML.
        match name.as_str() {
            "class" if class.is_none() => class = Some(value.unwrap_or_default()),
            "id" if id.is_none() => id = Some(value.unwrap_or_default().trim().to_owned()),
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn css(content: &str) -> CitedMarkup {
        CitedMarkup::from_files([("styles.css", content)])
    }

    fn scss(content: &str) -> CitedMarkup {
        CitedMarkup::from_files([("styles.scss", content)])
    }

    fn html(content: &str) -> CitedMarkup {
        CitedMarkup::from_files([("index.html", content)])
    }

    fn values(markup: &CitedMarkup, token: &str) -> Option<Vec<String>> {
        markup
            .declared_values(token)
            .map(|set| set.into_iter().collect())
    }

    #[test]
    fn braces_and_comment_markers_inside_strings_change_nothing() {
        let sheet = css(".quote::before { content: \"}{ /* \"; }\n.after-string { color: red; }");
        assert!(sheet.has_component("after-string"));
        assert_eq!(
            values(&sheet, ".quote::before content"),
            Some(vec!["\"}{ /* \"".into()])
        );
        assert_eq!(
            values(&sheet, ".after-string color"),
            Some(vec!["red".into()])
        );

        let sheet = css("a[title='x{y,z}'] { color: red; } .after-attribute { margin: 0; }");
        assert!(sheet.has_component("after-attribute"));
        assert!(!sheet.has_component("y"));
        assert!(!sheet.has_component("z"));
        assert!(sheet.has_component("a"));
    }

    #[test]
    fn data_urls_are_read_whole() {
        let sheet = css(".icon { background: url(data:image/svg+xml;utf8,<svg xmlns='http://www.w3.org/2000/svg'>{}</svg>); }\n.after-url { color: blue; }");
        assert!(sheet.has_component("after-url"));
        assert!(!sheet.has_component("svg"));
        assert_eq!(
            values(&sheet, ".icon background"),
            Some(vec![
                "url(data:image/svg+xml;utf8,<svg xmlns='http://www.w3.org/2000/svg'>{}</svg>)"
                    .into()
            ])
        );
    }

    #[test]
    fn an_unterminated_comment_runs_to_the_end() {
        let sheet = css(".real { color: red; } /* .ghost { color: red; }");
        assert!(sheet.has_component("real"));
        assert!(!sheet.has_component("ghost"));
    }

    #[test]
    fn line_comments_are_scss_and_less_only_and_never_inside_strings_or_urls() {
        let source = ".a { color: red; } // .ghost { color: red; }\n.b { background: url(//cdn.example/x.png); } .c { content: \"//\"; } .d { color: blue; }";
        let sheet = scss(source);
        for name in ["a", "b", "c", "d"] {
            assert!(sheet.has_component(name), "{name}");
        }
        assert!(!sheet.has_component("ghost"));
        assert_eq!(
            values(&sheet, ".b background"),
            Some(vec!["url(//cdn.example/x.png)".into()])
        );
        assert_eq!(values(&sheet, ".c content"), Some(vec!["\"//\"".into()]));
        let less = CitedMarkup::from_files([("styles.less", ".x { color: red; } // .ghost {}")]);
        assert!(!less.has_component("ghost"));
    }

    #[test]
    fn selector_lists_split_on_top_level_commas_only() {
        let sheet = css(":is(.one, .two) > li, .three { color: red; }");
        for name in ["one", "two", "three", "li"] {
            assert!(sheet.has_component(name), "{name}");
        }
        assert_eq!(
            values(&sheet, ":is(.one, .two) > li color"),
            Some(vec!["red".into()])
        );
        assert_eq!(
            values(&sheet, ":is(.one,.two)>li color"),
            Some(vec!["red".into()])
        );
        assert_eq!(values(&sheet, ".three color"), Some(vec!["red".into()]));
        assert_eq!(values(&sheet, ":is(.one color"), None);
        assert_eq!(values(&sheet, ".one, .three color"), None);
    }

    /// A token may name a selector list as a cited rule writes it (the roombook-move run's
    /// `select, input, button padding`): it is grounded when every selector in the list sets
    /// the property, with the values they all share.
    #[test]
    fn a_selector_list_is_grounded_when_every_selector_sets_the_property() {
        let sheet = css("select, input, button { font: inherit; padding: .4rem .6rem; }\n.a { color: red; }\n.b { color: blue; }\n.c { color: red; }");
        assert_eq!(
            values(&sheet, "select, input, button padding"),
            Some(vec![".4rem .6rem".into()])
        );
        assert_eq!(
            values(&sheet, "button, select padding"),
            Some(vec![".4rem .6rem".into()])
        );
        // One selector in the list sets no such property: not grounded.
        assert_eq!(values(&sheet, "select, .a padding"), None);
        // Each sets it, to different values: grounded, but no value matches.
        assert_eq!(values(&sheet, ".a, .b color"), Some(vec![]));
        assert_eq!(values(&sheet, ".a, .c color"), Some(vec!["red".into()]));
    }

    #[test]
    fn only_selector_arguments_name_elements() {
        let sheet = css("li:nth-child(odd), p:lang(en), div:dir(rtl), :not(aside), :where(nav), :has(> figure) { color: red; }");
        for name in ["li", "p", "div", "aside", "nav", "figure"] {
            assert!(sheet.has_component(name), "{name}");
        }
        for name in ["odd", "en", "rtl", "nth-child", "lang", "not"] {
            assert!(!sheet.has_component(name), "{name}");
        }
    }

    #[test]
    fn escaped_class_names_are_decoded() {
        let sheet = css(".md\\:grid-cols-2 { display: grid; } .\\31 0col { width: 10%; }");
        assert!(sheet.has_component("md:grid-cols-2"));
        assert!(sheet.has_component(".md:grid-cols-2"));
        assert!(!sheet.has_component("md"));
        assert!(!sheet.has_component("grid-cols-2"));
        assert!(sheet.has_component("10col"));
    }

    #[test]
    fn element_names_and_properties_ignore_case_but_classes_do_not() {
        let sheet = css("BODY { BACKGROUND: #fff; } .Card { Padding: 4px; }");
        assert!(sheet.has_component("body"));
        assert!(sheet.has_component("Body"));
        assert!(sheet.has_component("Card"));
        assert!(!sheet.has_component("card"));
        assert_eq!(values(&sheet, "body background"), Some(vec!["#fff".into()]));
        assert_eq!(values(&sheet, "Body Background"), Some(vec!["#fff".into()]));
        assert_eq!(values(&sheet, ".Card padding"), Some(vec!["4px".into()]));
        assert_eq!(values(&sheet, ".card padding"), None);
    }

    #[test]
    fn custom_properties_are_not_rule_tokens() {
        let sheet = css(":root { --Accent: #123; color: red; }");
        assert_eq!(values(&sheet, ":root --Accent"), None);
        assert_eq!(values(&sheet, ":root --accent"), None);
        assert_eq!(values(&sheet, ":root color"), Some(vec!["red".into()]));
    }

    #[test]
    fn keyframes_are_found_by_keyword_not_substring() {
        let sheet = css("@-webkit-keyframes spin { from { opacity: 0 } to { opacity: 1 } }\n@keyframes fade { 50% { opacity: .5 } }\n@supports not (animation-name: keyframes) { .shown { color: red; } }\n@media (min-width: 40em) { .wide { display: flex; } }");
        for name in ["from", "to", "spin", "fade", "keyframes"] {
            assert!(!sheet.has_component(name), "{name}");
        }
        assert!(sheet.has_component("shown"));
        assert!(sheet.has_component("wide"));
        assert_eq!(values(&sheet, "from opacity"), None);
        assert_eq!(values(&sheet, ".shown color"), Some(vec!["red".into()]));
    }

    #[test]
    fn a_leading_bom_is_ignored() {
        let sheet = css("\u{feff}body { margin: 0; }");
        assert!(sheet.has_component("body"));
        assert_eq!(values(&sheet, "body margin"), Some(vec!["0".into()]));
        let page = html("\u{feff}<main class=\"shell\"></main>");
        assert!(page.has_component("shell"));
        assert!(page.has_component("main"));
    }

    #[test]
    fn html_reads_only_real_open_tags_and_their_class_and_id() {
        let page = html(concat!(
            "<!doctype html><html class=\"no-js\"><head><title><b class=\"in-title\"></b></title>",
            "<meta class=\"meta-class\"><link rel=\"stylesheet\" href=\"card.css\"></head>",
            "<body><!-- <div class=\"commented\"></div> -->",
            "<script>const x = '<span class=\"scripted\">';</script>",
            "<textarea><em class=\"typed\"></em></textarea>",
            "<p data-class=\"data-only\" title=\"class=fake\">body text card-like words</p>",
            "<section id=\"two words\" class=\"panel  wide\" class=\"ignored\"></section>",
            "<div class=bare id=solo></div></body></html>"
        ));
        for name in [
            "panel",
            "wide",
            "two words",
            "bare",
            "solo",
            "section",
            "p",
            "div",
            "body",
        ] {
            assert!(page.has_component(name), "{name}");
        }
        for name in [
            "commented",
            "scripted",
            "typed",
            "in-title",
            "b",
            "em",
            "span",
            "data-only",
            "fake",
            "card-like",
            "words",
            "two",
            "ignored",
            "html",
            "head",
            "meta",
            "link",
            "title",
            "script",
            "no-js",
            "meta-class",
            "card",
            "stylesheet",
        ] {
            assert!(!page.has_component(name), "{name}");
        }
    }

    #[test]
    fn style_blocks_in_html_are_stylesheets() {
        let page = html(
            "<style>.hero { margin: 0 auto; } html { font-size: 16px; }</style><p>.ghost { }</p>",
        );
        assert!(page.has_component("hero"));
        assert!(!page.has_component("ghost"));
        assert!(!page.has_component("html"));
        assert_eq!(values(&page, ".hero margin"), Some(vec!["0 auto".into()]));
        assert_eq!(values(&page, "html font-size"), Some(vec!["16px".into()]));
    }

    #[test]
    fn suggestions_are_distinct() {
        let page = html("<nav id=\"nav\" class=\"nav\"></nav>");
        assert_eq!(page.examples(10, |_| true), vec!["nav".to_owned()]);
    }

    #[test]
    fn hostile_files_stay_linear_and_capped() {
        let selectors: Vec<String> = (0..20_000).map(|n| format!(".s{n}")).collect();
        let declarations: Vec<String> = (0..20_000).map(|n| format!("p{n}: v")).collect();
        let rule = format!("{} {{ {} }}\n", selectors.join(","), declarations.join(";"));
        let started = std::time::Instant::now();
        let sheet = css(&rule.repeat(4));
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        assert!(sheet.sheets[0].by_selector.len() <= MAX_SELECTORS_PER_FILE);
        let declared: usize = sheet.sheets[0]
            .rules
            .iter()
            .map(|rule| rule.declarations.len())
            .sum();
        assert!(declared <= MAX_DECLARATIONS_PER_FILE);
        assert_eq!(values(&sheet, ".s0 p0"), Some(vec!["v".into()]));
        assert!(!sheet.has_component(&format!("s{MAX_SELECTORS_PER_FILE}")));

        let nested = format!(
            "{}.deep{} {{ color: red; }}",
            ":is(".repeat(200_000),
            ")".repeat(200_000)
        );
        let started = std::time::Instant::now();
        let sheet = css(&nested);
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        assert!(!sheet.has_component("deep"));

        let unclosed = format!("{}{}", "[\"".repeat(100_000), "<div class=x");
        let started = std::time::Instant::now();
        css(&unclosed);
        html(&"<a ".repeat(200_000));
        html(&"<!--".repeat(200_000));
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
    }

    #[test]
    fn a_raw_text_element_ends_only_at_its_own_end_tag() {
        let page = html("<script>x = \"</scripture><div class='ghost'>\";</script ><div class=\"real\"></div><style>.a { color: red; }</STYLE><p class=\"after-style\"></p>");
        assert!(!page.has_component("ghost"));
        assert!(page.has_component("real"));
        assert!(page.has_component("a"));
        assert!(page.has_component("after-style"));
        let page = html("<script>const s = '<b class=\"ghost\">';</script");
        assert!(!page.has_component("ghost"));
    }

    #[test]
    fn mismatched_closers_do_not_end_a_group() {
        for source in [
            "div[data-x=a) .ghost] { color: red; }",
            "li:nth-child(2n] .ghost) { color: red; }",
            "a[title=\"(\"] , b[data-x=a) , .ghost] { color: red; }",
            "div[data-x=a[b] .ghost] { color: red; }",
            "div[data-x=a(b] .ghost) { color: red; }",
            "div[data-x=a[b] , .ghost { color: red; }",
        ] {
            let sheet = css(source);
            assert!(!sheet.has_component("ghost"), "{source}");
            assert_eq!(values(&sheet, ".ghost color"), None, "{source}");
        }
        let sheet = css("li:nth-child(2n], .ghost) { color: red; }");
        assert_eq!(
            values(&sheet, "li:nth-child(2n], .ghost) color"),
            Some(vec!["red".into()])
        );
        assert!(sheet.has_component("li"));
        assert!(!sheet.has_component("ghost"));
    }

    #[test]
    fn carriage_returns_and_form_feeds_are_newlines() {
        let sheet = css(".a { content: \"x\\\r\ny\"; }\r\n.after { color: red; }");
        assert!(sheet.has_component("after"));
        assert_eq!(values(&sheet, ".after color"), Some(vec!["red".into()]));
        assert_eq!(values(&sheet, ".a content"), Some(vec!["\"x\\ y\"".into()]));
        for newline in ["\r", "\x0c", "\r\n"] {
            let sheet = scss(&format!(
                ".a {{ color: red; }} // .ghost {{ }}{newline}.b {{ color: blue; }}"
            ));
            assert!(sheet.has_component("b"), "{newline:?}");
            assert!(!sheet.has_component("ghost"), "{newline:?}");
            let sheet = css(&format!(
                ".a {{ content: \"open{newline}; }} .b {{ color: blue; }}"
            ));
            assert!(sheet.has_component("b"), "{newline:?}");
        }
    }

    #[test]
    fn double_slashes_are_not_comments_in_plain_css() {
        let source = ".a { color: red; } // .b { color: blue; }";
        let plain = css(source);
        assert!(plain.has_component("a"));
        assert!(plain.has_component("b"));
        let scss = scss(source);
        assert!(scss.has_component("a"));
        assert!(!scss.has_component("b"));
    }

    #[test]
    fn tag_names_end_at_whitespace_or_the_tag_end() {
        let page = html("Mail <alice@example.com> or <bob.smith class=\"ghost\"> and <x-card/><nav\tclass=\"menu\">");
        for name in ["alice", "bob", "bob.smith", "ghost"] {
            assert!(!page.has_component(name), "{name}");
        }
        assert!(page.has_component("x-card"));
        assert!(page.has_component("nav"));
        assert!(page.has_component("menu"));

        let page = html("<main class=\"real\"></main><div class=\"ghost\" id=\"open\"");
        assert!(page.has_component("real"));
        for name in ["ghost", "open", "div"] {
            assert!(!page.has_component(name), "{name}");
        }
    }

    #[test]
    fn xhtml_cdata_sections_are_skipped_whole() {
        let source = "<svg><![CDATA[ a > b <div class=\"ghost\"> ]]></svg><p class=\"real\"/>";
        let page = CitedMarkup::from_files([("page.xhtml", source)]);
        assert!(!page.has_component("ghost"));
        assert!(!page.has_component("div"));
        assert!(page.has_component("real"));
        let page = CitedMarkup::from_files([("page.xhtml", "<![CDATA[ <div class=\"ghost\">")]);
        assert!(!page.has_component("ghost"));
    }

    #[test]
    fn style_blocks_in_one_page_share_one_stylesheet_and_cap() {
        let block = |prefix: &str| {
            let selectors: Vec<String> = (0..5_000).map(|n| format!(".{prefix}{n}")).collect();
            format!("<style>{} {{ color: red; }}</style>", selectors.join(","))
        };
        let page = html(&format!("{}<p></p>{}", block("a"), block("b")));
        assert_eq!(page.sheets.len(), 1);
        assert!(page.sheets[0].by_selector.len() <= MAX_SELECTORS_PER_FILE);
        assert!(page.has_component("a4999"));
        assert!(page.has_component("b0"));
        assert!(!page.has_component("b4999"));
        assert_eq!(values(&page, ".b0 color"), Some(vec!["red".into()]));
        assert_eq!(values(&page, ".b4999 color"), None);
    }
}
