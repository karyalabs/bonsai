//! A small YAML reader for the parts of CI files Bonsai looks at: block
//! mappings and sequences, flow `[…]` and `{…}` collections, plain and
//! quoted scalars, block scalars (`|`, `>`) and comments. Only the first
//! document is read. Anchors, aliases, tags and complex keys aren't
//! understood; whatever holds them reads as plain text or is skipped, which
//! is enough for finding a workflow's inputs.

/// A YAML value. Scalars stay text: `true` and `3` are `Scalar("true")`
/// and `Scalar("3")`, and `null` or nothing is [`Yaml::Null`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Yaml {
    Null,
    Scalar(String),
    Seq(Vec<Yaml>),
    /// Keys in file order.
    Map(Vec<(String, Yaml)>),
}

impl Yaml {
    /// The value under `key`, if this is a mapping that has it.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Yaml> {
        match self {
            Yaml::Map(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    /// The text of a scalar.
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Yaml::Scalar(text) => Some(text),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_map(&self) -> Option<&[(String, Yaml)]> {
        match self {
            Yaml::Map(entries) => Some(entries),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_seq(&self) -> Option<&[Yaml]> {
        match self {
            Yaml::Seq(items) => Some(items),
            _ => None,
        }
    }

    /// A YAML boolean, in the spellings CI hosts accept.
    #[must_use]
    pub fn as_bool(&self) -> Option<bool> {
        match self.as_str()?.to_ascii_lowercase().as_str() {
            "true" | "yes" | "on" => Some(true),
            "false" | "no" | "off" => Some(false),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
struct Line {
    indent: usize,
    text: String,
}

/// Reads the first document of `text`. Anything it can't make sense of
/// reads as [`Yaml::Null`] or is left out.
#[must_use]
pub fn parse(text: &str) -> Yaml {
    let mut lines = Vec::new();
    let mut raw = text.lines().peekable();
    while let Some(line) = raw.next() {
        let trimmed = line.trim_end();
        if trimmed == "---" || trimmed.starts_with("--- ") {
            if lines.is_empty() {
                continue;
            }
            break;
        }
        if trimmed == "..." {
            break;
        }
        let content = strip_comment(trimmed);
        if content.trim().is_empty() {
            continue;
        }
        let indent = content.len() - content.trim_start_matches(' ').len();
        let body = content.trim_start_matches(' ').to_owned();
        // A block scalar keeps its lines as they are, comments and all.
        if let Some(header) = block_scalar_header(&body) {
            // Its lines are those indented past the key that holds it.
            let indent_key = indent + item_offset(&body);
            lines.push(Line { indent, text: body });
            let mut block = Vec::new();
            while let Some(next) = raw.peek() {
                let next_indent = next.len() - next.trim_start_matches(' ').len();
                if next.trim().is_empty() || next_indent > indent_key {
                    block.push((*next).to_owned());
                    raw.next();
                } else {
                    break;
                }
            }
            lines.push(Line {
                indent: usize::MAX,
                text: fold_block(&block, header),
            });
            continue;
        }
        lines.push(Line { indent, text: body });
    }
    let mut at = 0;
    if lines.is_empty() {
        return Yaml::Null;
    }
    let indent = lines[0].indent;
    block(&mut lines, &mut at, indent)
}

/// How far past a line's indent its key starts, after any `- `; none for
/// a line with no key.
fn item_offset(body: &str) -> usize {
    let mut item = body;
    while let Some(rest) = item.strip_prefix("- ") {
        item = rest.trim_start();
    }
    if split_key(item).is_some() {
        body.len() - item.len()
    } else {
        0
    }
}

/// `|`, `>` and their chomping and indent marks, as the end of a line.
fn block_scalar_header(body: &str) -> Option<char> {
    let mut item = body;
    while let Some(rest) = item.strip_prefix("- ") {
        item = rest.trim_start();
    }
    let value = split_key(item).map_or(item, |(_, value)| value);
    let mut chars = value.chars();
    let style = chars.next().filter(|c| *c == '|' || *c == '>')?;
    chars
        .all(|c| c == '-' || c == '+' || c.is_ascii_digit())
        .then_some(style)
}

/// A block scalar's lines, without their common indent: kept as lines for
/// `|`, joined with spaces for `>`.
fn fold_block(block: &[String], style: char) -> String {
    let indent = block
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.len() - l.trim_start_matches(' ').len())
        .min()
        .unwrap_or(0);
    let lines: Vec<&str> = block
        .iter()
        .map(|l| l.get(indent..).unwrap_or("").trim_end())
        .collect();
    let text = if style == '|' {
        lines.join("\n")
    } else {
        let mut out = String::new();
        for line in lines {
            if line.is_empty() {
                out.push('\n');
            } else {
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push(' ');
                }
                out.push_str(line);
            }
        }
        out
    };
    text.trim_end().to_owned()
}

/// The line without a trailing `# comment`, leaving `#` inside quotes and
/// in the middle of a word alone.
fn strip_comment(line: &str) -> &str {
    let mut quote = None;
    let mut prev = ' ';
    for (index, c) in line.char_indices() {
        match quote {
            Some(q) if c == q => quote = None,
            None if (c == '"' || c == '\'')
                && (prev == ' '
                    || prev == ':'
                    || prev == '['
                    || prev == '{'
                    || prev == ','
                    || index == 0) =>
            {
                quote = Some(c);
            }
            None if c == '#' && (index == 0 || prev == ' ' || prev == '\t') => {
                return &line[..index];
            }
            Some(_) | None => {}
        }
        prev = c;
    }
    line
}

/// Splits `key: value` (or `key:`) at its colon, outside quotes. The key
/// is unquoted.
fn split_key(text: &str) -> Option<(String, &str)> {
    let bytes = text.as_bytes();
    let (key_end, rest_start) = match bytes.first() {
        Some(b'"' | b'\'') => {
            let quote = bytes[0];
            let close = text[1..].find(quote as char)? + 1;
            let after = &text[close + 1..];
            let colon = after.find(':')?;
            if !after[..colon].trim().is_empty() {
                return None;
            }
            (close + 1, close + 1 + colon + 1)
        }
        Some(b'[' | b'{') => return None,
        _ => {
            let mut found = None;
            for (index, c) in text.char_indices() {
                if c == ':' {
                    let next = text[index + 1..].chars().next();
                    if next.is_none_or(|n| n == ' ' || n == '\t') {
                        found = Some(index);
                        break;
                    }
                }
            }
            let colon = found?;
            (colon, colon + 1)
        }
    };
    let key = scalar(text[..key_end].trim());
    let key = match key {
        Yaml::Scalar(key) => key,
        _ => String::new(),
    };
    Some((key, text[rest_start..].trim()))
}

/// A block at `indent`: a sequence if its first line starts with `-`,
/// else a mapping, else a lone scalar.
fn block(lines: &mut [Line], at: &mut usize, indent: usize) -> Yaml {
    let Some(first) = lines.get(*at) else {
        return Yaml::Null;
    };
    if first.indent == usize::MAX {
        let text = first.text.clone();
        *at += 1;
        return Yaml::Scalar(text);
    }
    if is_item(&first.text) {
        sequence(lines, at, indent)
    } else if split_key(&first.text).is_some() {
        mapping(lines, at, indent)
    } else {
        // A scalar on lines of its own, as a continued plain value.
        let mut text = String::new();
        while let Some(line) = lines.get(*at) {
            if line.indent < indent || line.indent == usize::MAX {
                break;
            }
            if !text.is_empty() {
                text.push(' ');
            }
            text.push_str(line.text.trim());
            *at += 1;
        }
        inline(&text)
    }
}

fn is_item(text: &str) -> bool {
    text == "-" || text.starts_with("- ")
}

fn sequence(lines: &mut [Line], at: &mut usize, indent: usize) -> Yaml {
    let mut items = Vec::new();
    while let Some(line) = lines.get(*at) {
        if line.indent != indent || !is_item(&line.text) {
            break;
        }
        let rest = line.text.get(1..).unwrap_or("").to_owned();
        let content = rest.trim_start().to_owned();
        let content = content.as_str();
        if content.is_empty() {
            *at += 1;
            items.push(child(lines, at, indent));
            continue;
        }
        // The item's own content, moved to where it starts so a mapping
        // in it lines up with its later keys.
        let column = indent + 1 + (rest.len() - content.len());
        lines[*at] = Line {
            indent: column,
            text: content.to_owned(),
        };
        if is_item(content) || split_key(content).is_some() {
            items.push(block(lines, at, column));
        } else if block_scalar_header(content).is_some() {
            *at += 1;
            match lines.get(*at) {
                Some(next) if next.indent == usize::MAX => {
                    items.push(Yaml::Scalar(next.text.clone()));
                    *at += 1;
                }
                _ => items.push(Yaml::Scalar(String::new())),
            }
        } else {
            *at += 1;
            items.push(value_with_continuation(content, lines, at, indent));
        }
    }
    Yaml::Seq(items)
}

fn mapping(lines: &mut [Line], at: &mut usize, indent: usize) -> Yaml {
    let mut entries = Vec::new();
    while let Some(line) = lines.get(*at) {
        if line.indent != indent || is_item(&line.text) {
            break;
        }
        let Some((key, value)) = split_key(&line.text) else {
            // Not a key: skip it and anything under it.
            *at += 1;
            while lines.get(*at).is_some_and(|l| l.indent > indent) {
                *at += 1;
            }
            continue;
        };
        let value = value.to_owned();
        *at += 1;
        let parsed = if value.is_empty() {
            // A sequence may sit at the key's own indent.
            match lines.get(*at) {
                Some(next) if next.indent == indent && is_item(&next.text) => {
                    sequence(lines, at, indent)
                }
                _ => child(lines, at, indent),
            }
        } else if block_scalar_header(&value).is_some() {
            match lines.get(*at) {
                Some(next) if next.indent == usize::MAX => {
                    let text = next.text.clone();
                    *at += 1;
                    Yaml::Scalar(text)
                }
                _ => Yaml::Scalar(String::new()),
            }
        } else {
            value_with_continuation(&value, lines, at, indent)
        };
        entries.push((key, parsed));
    }
    Yaml::Map(entries)
}

/// What's nested under a line at `indent`, or null if nothing is.
fn child(lines: &mut [Line], at: &mut usize, indent: usize) -> Yaml {
    match lines.get(*at) {
        Some(next) if next.indent > indent => {
            let deeper = next.indent;
            block(lines, at, deeper)
        }
        _ => Yaml::Null,
    }
}

/// An inline value, with any more-indented lines after it as its
/// continuation: a flow collection or plain scalar over several lines.
fn value_with_continuation(value: &str, lines: &[Line], at: &mut usize, indent: usize) -> Yaml {
    let mut text = value.to_owned();
    while let Some(next) = lines.get(*at) {
        if next.indent <= indent || next.indent == usize::MAX {
            break;
        }
        text.push(' ');
        text.push_str(next.text.trim());
        *at += 1;
    }
    inline(&text)
}

/// A value written on one line: a flow collection or a scalar.
fn inline(text: &str) -> Yaml {
    let text = text.trim();
    if text.starts_with('[') || text.starts_with('{') {
        let chars: Vec<char> = text.chars().collect();
        let mut at = 0;
        return flow(&chars, &mut at);
    }
    scalar(text)
}

fn scalar(text: &str) -> Yaml {
    let text = text.trim();
    if let Some(inner) = text.strip_prefix('"').and_then(|t| t.strip_suffix('"')) {
        return Yaml::Scalar(unescape(inner));
    }
    if let Some(inner) = text.strip_prefix('\'').and_then(|t| t.strip_suffix('\'')) {
        return Yaml::Scalar(inner.replace("''", "'"));
    }
    match text {
        "" | "~" | "null" | "Null" | "NULL" => Yaml::Null,
        _ => Yaml::Scalar(text.to_owned()),
    }
}

fn unescape(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('0') => out.push('\0'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

fn skip_space(chars: &[char], at: &mut usize) {
    while chars.get(*at).is_some_and(|c| c.is_whitespace()) {
        *at += 1;
    }
}

/// A flow collection or scalar starting at `at`, up to the `,`, `]` or
/// `}` that ends it.
fn flow(chars: &[char], at: &mut usize) -> Yaml {
    skip_space(chars, at);
    match chars.get(*at) {
        Some('[') => {
            *at += 1;
            let mut items = Vec::new();
            loop {
                skip_space(chars, at);
                match chars.get(*at) {
                    None => break,
                    Some(']') => {
                        *at += 1;
                        break;
                    }
                    Some(',') => *at += 1,
                    _ => {
                        let before = *at;
                        items.push(flow(chars, at));
                        if *at == before {
                            *at += 1;
                        }
                    }
                }
            }
            Yaml::Seq(items)
        }
        Some('{') => {
            *at += 1;
            let mut entries = Vec::new();
            loop {
                skip_space(chars, at);
                match chars.get(*at) {
                    None => break,
                    Some('}') => {
                        *at += 1;
                        break;
                    }
                    Some(',') => *at += 1,
                    _ => {
                        let before = *at;
                        let key = match flow_scalar(chars, at, true) {
                            Yaml::Scalar(key) => key,
                            _ => String::new(),
                        };
                        skip_space(chars, at);
                        let value = if chars.get(*at) == Some(&':') {
                            *at += 1;
                            flow(chars, at)
                        } else {
                            Yaml::Null
                        };
                        entries.push((key, value));
                        if *at == before {
                            *at += 1;
                        }
                    }
                }
            }
            Yaml::Map(entries)
        }
        _ => flow_scalar(chars, at, false),
    }
}

/// A scalar inside a flow collection; a key also ends at `: `.
fn flow_scalar(chars: &[char], at: &mut usize, key: bool) -> Yaml {
    skip_space(chars, at);
    if let Some(&quote) = chars.get(*at).filter(|c| **c == '"' || **c == '\'') {
        let start = *at;
        *at += 1;
        while let Some(&c) = chars.get(*at) {
            *at += 1;
            if c == '\\' && quote == '"' {
                *at += 1;
            } else if c == quote {
                if quote == '\'' && chars.get(*at) == Some(&'\'') {
                    *at += 1;
                    continue;
                }
                break;
            }
        }
        let text: String = chars[start..(*at).min(chars.len())].iter().collect();
        return scalar(&text);
    }
    let start = *at;
    while let Some(&c) = chars.get(*at) {
        if c == ',' || c == ']' || c == '}' {
            break;
        }
        if key && c == ':' && chars.get(*at + 1).is_none_or(|n| n.is_whitespace()) {
            break;
        }
        *at += 1;
    }
    let text: String = chars[start..*at].iter().collect();
    scalar(&text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(text: &str) -> Yaml {
        Yaml::Scalar(text.to_owned())
    }

    #[test]
    fn reads_nested_mappings_and_sequences() {
        let yaml = parse(
            "name: CI # the name\non:\n  push:\n    branches: [main, 'release/*']\n  workflow_dispatch:\njobs:\n  - a\n  - b: 1\n    c: two\n",
        );
        assert_eq!(yaml.get("name"), Some(&s("CI")));
        let on = yaml.get("on").unwrap();
        assert_eq!(
            on.get("push").unwrap().get("branches"),
            Some(&Yaml::Seq(vec![s("main"), s("release/*")]))
        );
        assert_eq!(on.get("workflow_dispatch"), Some(&Yaml::Null));
        let jobs = yaml.get("jobs").unwrap().as_seq().unwrap();
        assert_eq!(jobs[0], s("a"));
        assert_eq!(jobs[1].get("b"), Some(&s("1")));
        assert_eq!(jobs[1].get("c"), Some(&s("two")));
    }

    #[test]
    fn reads_sequences_at_their_keys_indent_and_flow_maps() {
        let yaml = parse(
            "parameters:\n- name: image\n  values:\n  - ubuntu\n  - macos\n- {name: debug, type: boolean, default: false}\n",
        );
        let params = yaml.get("parameters").unwrap().as_seq().unwrap();
        assert_eq!(params.len(), 2);
        assert_eq!(params[0].get("name"), Some(&s("image")));
        assert_eq!(
            params[0].get("values"),
            Some(&Yaml::Seq(vec![s("ubuntu"), s("macos")]))
        );
        assert_eq!(params[1].get("type"), Some(&s("boolean")));
        assert_eq!(
            params[1].get("default").and_then(Yaml::as_bool),
            Some(false)
        );
    }

    #[test]
    fn reads_quoted_and_block_scalars() {
        let yaml = parse(
            "a: \"x: #1 \\\"y\\\"\"\nb: 'it''s'\nc: |\n  line one\n  # not a comment\n\n  line three\nd: >-\n  folded\n  text\ne: ~\nf: http://example.com/a#b\n",
        );
        assert_eq!(yaml.get("a"), Some(&s("x: #1 \"y\"")));
        assert_eq!(yaml.get("b"), Some(&s("it's")));
        assert_eq!(
            yaml.get("c"),
            Some(&s("line one\n# not a comment\n\nline three"))
        );
        assert_eq!(yaml.get("d"), Some(&s("folded text")));
        assert_eq!(yaml.get("e"), Some(&Yaml::Null));
        assert_eq!(yaml.get("f"), Some(&s("http://example.com/a#b")));
        let yaml = parse("list:\n  - |\n    one\n    two\n  - key: >\n      three\n    other: 4\n");
        let list = yaml.get("list").unwrap().as_seq().unwrap();
        assert_eq!(list[0], s("one\ntwo"));
        assert_eq!(list[1].get("key"), Some(&s("three")));
        assert_eq!(list[1].get("other"), Some(&s("4")));
    }

    #[test]
    fn reads_only_the_first_document() {
        let yaml = parse("---\nspec:\n  inputs:\n    env:\n---\nbuild:\n  script: make\n");
        assert!(yaml.get("spec").is_some());
        assert!(yaml.get("build").is_none());
    }

    #[test]
    fn flow_collections_can_span_lines_and_nest() {
        let yaml = parse("options: [\n  a,\n  \"b, c\",\n  {d: [1, 2]}\n]\nnext: x\n");
        let options = yaml.get("options").unwrap().as_seq().unwrap();
        assert_eq!(options[0], s("a"));
        assert_eq!(options[1], s("b, c"));
        assert_eq!(options[2].get("d"), Some(&Yaml::Seq(vec![s("1"), s("2")])));
        assert_eq!(yaml.get("next"), Some(&s("x")));
    }

    #[test]
    fn tolerates_what_it_doesnt_understand() {
        assert_eq!(parse(""), Yaml::Null);
        assert_eq!(parse("# only a comment\n"), Yaml::Null);
        let yaml = parse("a: [unclosed\nb: {x\n");
        assert!(yaml.get("a").is_some());
        let yaml = parse("key: value\n  stray: line\nother: 1\n");
        assert_eq!(yaml.get("other"), Some(&s("1")));
    }
}
