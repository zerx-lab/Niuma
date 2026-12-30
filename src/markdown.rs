//! Markdown as elements, by a small block parser. What a page got from outside
//! is only ever text nodes and the elements written here: HTML stays text,
//! except that comments are left out, and only web and mail addresses become
//! links.

use std::ops::Range;

use brayer::{
    base::Link,
    icons::{Icon, IconHandle},
    ui::{Document, NodeId, Tag},
};

use crate::{
    text,
    ui::{element, text_element},
};

/// Quotes, lists and emphasis nested deeper than this stay plain text.
const DEPTH: u8 = 8;

/// Rendered Markdown in one element of class `md`.
pub struct Markdown {
    host: NodeId,
    source: String,
    /// The source of each block and its element.
    blocks: Vec<(String, NodeId)>,
}

impl Markdown {
    pub fn mount(doc: &mut Document, parent: NodeId) -> Self {
        Self {
            host: element(doc, parent, Tag::Div, "md"),
            source: String::new(),
            blocks: Vec::new(),
        }
    }

    /// Shows `source`. A block that reads as before keeps its element.
    pub fn set(&mut self, doc: &mut Document, source: &str) {
        if self.source == source {
            return;
        }
        source.clone_into(&mut self.source);
        let lines: Vec<&str> = source.lines().collect();
        let mut at = 0;
        let mut index = 0;
        while let Some(range) = next_block(&lines, at) {
            at = range.end;
            let lines = &lines[range];
            let block = lines.join("\n");
            if self
                .blocks
                .get(index)
                .is_none_or(|(held, _)| *held != block)
            {
                let node = build(doc, lines, 0);
                match self.blocks.get_mut(index) {
                    Some(slot) => {
                        doc.insert_before(self.host, node, Some(slot.1));
                        doc.remove(slot.1);
                        *slot = (block, node);
                    }
                    None => {
                        doc.append(self.host, node);
                        self.blocks.push((block, node));
                    }
                }
            }
            index += 1;
        }
        for (_, node) in self.blocks.drain(index.min(self.blocks.len())..) {
            doc.remove(node);
        }
    }
}

/// The opening of a fenced code block: the fence character and its length.
fn fence(line: &str) -> Option<(char, usize)> {
    let line = line.trim_start();
    let mark = line.chars().next().filter(|&c| c == '`' || c == '~')?;
    let count = line.chars().take_while(|&c| c == mark).count();
    (count >= 3 && !(mark == '`' && line[count..].contains('`'))).then_some((mark, count))
}

fn closes(line: &str, (mark, count): (char, usize)) -> bool {
    let line = line.trim();
    line.len() >= count && line.chars().all(|c| c == mark)
}

fn heading(line: &str) -> Option<(usize, &str)> {
    let line = line.trim_start();
    let level = line.bytes().take_while(|&b| b == b'#').count();
    let rest = &line[level..];
    ((1..=6).contains(&level) && (rest.is_empty() || rest.starts_with(' ')))
        .then(|| (level, rest.trim().trim_end_matches('#').trim_end()))
}

fn rule(line: &str) -> bool {
    let mut marks = line.trim().chars().filter(|c| !c.is_whitespace());
    let Some(first) = marks.next().filter(|c| matches!(c, '-' | '*' | '_')) else {
        return false;
    };
    let mut count = 1;
    marks.all(|c| {
        count += 1;
        c == first
    }) && count >= 3
}

fn quote(line: &str) -> Option<&str> {
    let rest = line.trim_start().strip_prefix('>')?;
    Some(rest.strip_prefix(' ').unwrap_or(rest))
}

#[derive(Clone, Copy)]
struct Marker {
    indent: usize,
    /// Where the item's text starts.
    content: usize,
    /// The number of a numbered item.
    number: Option<u64>,
}

fn marker(line: &str) -> Option<Marker> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    let rest = &line[indent..];
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    let (width, number) = if digits == 0 {
        rest.starts_with(['-', '*', '+']).then_some((1, None))?
    } else if digits <= 9 && rest[digits..].starts_with(['.', ')']) {
        (digits + 1, Some(rest[..digits].parse().ok()?))
    } else {
        return None;
    };
    let after = &rest[width..];
    let spaces = after.len() - after.trim_start_matches(' ').len();
    (spaces > 0 || after.is_empty()).then_some(Marker {
        indent,
        content: indent + width + spaces.clamp(1, 4),
        number,
    })
}

/// The cells of a table row, without the outer pipes.
fn cells(line: &str) -> Vec<&str> {
    let line = line.trim();
    let line = line.strip_prefix('|').unwrap_or(line);
    let mut cells = Vec::new();
    let (mut start, mut code, mut escaped) = (0, false, false);
    for (at, c) in line.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '`' => code = !code,
            '|' if !code => {
                cells.push(line[start..at].trim());
                start = at + 1;
            }
            _ => {}
        }
    }
    if start < line.len() {
        cells.push(line[start..].trim());
    }
    cells
}

/// Whether the lines open with a table's head and its `---` row.
fn table(lines: &[&str]) -> bool {
    lines[0].contains('|')
        && lines.get(1).is_some_and(|line| {
            line.contains('-')
                && line.chars().all(|c| "|-: \t".contains(c))
                && cells(line).len() == cells(lines[0]).len()
        })
}

/// The lines of the HTML comment that starts at `lines[0]`. The daemon keeps
/// notes for itself in them, which nobody reads here.
fn comment(lines: &[&str]) -> Option<usize> {
    if !lines[0].trim_start().starts_with("<!--") {
        return None;
    }
    let end = lines.iter().position(|line| line.contains("-->"))?;
    lines[end].trim_end().ends_with("-->").then_some(end + 1)
}

/// Whether `lines[0]` opens a block that ends a paragraph before it.
fn interrupts(lines: &[&str]) -> bool {
    let line = lines[0];
    comment(lines).is_some()
        || fence(line).is_some()
        || heading(line).is_some()
        || rule(line)
        || quote(line).is_some()
        || marker(line).is_some_and(|m| m.number.is_none_or(|n| n == 1))
        || table(lines)
}

/// The lines of the block that starts at `lines[0]`, which is not blank.
fn block_len(lines: &[&str]) -> usize {
    let first = lines[0];
    if let Some(open) = fence(first) {
        return lines[1..]
            .iter()
            .position(|line| closes(line, open))
            .map_or(lines.len(), |at| at + 2);
    }
    if heading(first).is_some() || rule(first) {
        return 1;
    }
    if quote(first).is_some() {
        return 1 + lines[1..]
            .iter()
            .take_while(|line| quote(line).is_some())
            .count();
    }
    if let Some(start) = marker(first) {
        return list_len(lines, start);
    }
    if table(lines) {
        return 2 + lines[2..]
            .iter()
            .take_while(|line| line.contains('|'))
            .count();
    }
    let mut end = 1;
    while end < lines.len() && !lines[end].trim().is_empty() && !interrupts(&lines[end..]) {
        end += 1;
    }
    end
}

fn list_len(lines: &[&str], start: Marker) -> usize {
    let belongs = |line: &str| {
        line.len() - line.trim_start_matches(' ').len() >= start.indent + 2
            || marker(line).is_some_and(|m| {
                m.indent <= start.indent + 1 && m.number.is_some() == start.number.is_some()
            })
    };
    let mut end = 1;
    let mut at = 1;
    while at < lines.len() {
        let line = lines[at];
        if line.trim().is_empty() {
            at += 1;
            continue;
        }
        // A plain line right after an item goes on with it.
        let lazy = at == end && !interrupts(&lines[at..]) && marker(line).is_none();
        if !belongs(line) && !lazy {
            break;
        }
        at += 1;
        end = at;
    }
    end
}

/// The detached element of one block.
fn build(doc: &mut Document, lines: &[&str], depth: u8) -> NodeId {
    let first = lines[0];
    if depth >= DEPTH {
        let node = doc.create(Tag::P);
        doc.append_text(node, &lines.join("\n"));
        return node;
    }
    if let Some(open) = fence(first) {
        let node = doc.create(Tag::Pre);
        let code = element(doc, node, Tag::Code, "md-code");
        let end = if lines.len() > 1 && closes(lines[lines.len() - 1], open) {
            lines.len() - 1
        } else {
            lines.len()
        };
        let indent = first.len() - first.trim_start_matches(' ').len();
        let body: Vec<&str> = lines[1..end]
            .iter()
            .map(|line| strip_indent(line, indent))
            .collect();
        doc.append_text(code, &body.join("\n"));
        return node;
    }
    if let Some((level, title)) = heading(first) {
        // The framework has no smaller headings than the fourth.
        let tag = [Tag::H1, Tag::H2, Tag::H3, Tag::H4][level.min(4) - 1];
        let node = doc.create(tag);
        inline(doc, node, title, depth);
        return node;
    }
    if rule(first) {
        return doc.create(Tag::Hr);
    }
    if quote(first).is_some() {
        let node = doc.create(Tag::Blockquote);
        let inner: Vec<&str> = lines.iter().filter_map(|line| quote(line)).collect();
        blocks(doc, node, &inner, depth + 1);
        return node;
    }
    if let Some(start) = marker(first) {
        return list(doc, lines, start, depth);
    }
    if table(lines) {
        return grid(doc, lines);
    }
    let node = doc.create(Tag::P);
    let body: Vec<&str> = lines.iter().map(|line| line.trim()).collect();
    inline(doc, node, &body.join("\n"), depth);
    node
}

/// The lines of the first block from `at` on, past blank lines and comments.
fn next_block(lines: &[&str], mut at: usize) -> Option<Range<usize>> {
    while at < lines.len() {
        if lines[at].trim().is_empty() {
            at += 1;
        } else if let Some(len) = comment(&lines[at..]) {
            at += len;
        } else {
            return Some(at..at + block_len(&lines[at..]));
        }
    }
    None
}

/// Every block of `lines`, appended to `parent`.
fn blocks(doc: &mut Document, parent: NodeId, lines: &[&str], depth: u8) {
    let mut at = 0;
    while let Some(range) = next_block(lines, at) {
        at = range.end;
        let node = build(doc, &lines[range], depth);
        doc.append(parent, node);
    }
}

/// `line` without up to `indent` leading spaces.
fn strip_indent(line: &str, indent: usize) -> &str {
    let spaces = line.len() - line.trim_start_matches(' ').len();
    &line[spaces.min(indent)..]
}

fn list(doc: &mut Document, lines: &[&str], start: Marker, depth: u8) -> NodeId {
    let node = doc.create(if start.number.is_some() {
        Tag::Ol
    } else {
        Tag::Ul
    });
    if let Some(number) = start.number.filter(|&n| n != 1) {
        doc.set_attr(node, "start", number.to_string());
    }
    let mut at = 0;
    while at < lines.len() {
        let Some(item) = marker(lines[at]) else {
            at += 1;
            continue;
        };
        let mut end = at + 1;
        while end < lines.len() && marker(lines[end]).is_none_or(|m| m.indent > start.indent + 1) {
            end += 1;
        }
        let mut head = lines[at].get(item.content..).unwrap_or("");
        let done = [("[ ] ", false), ("[x] ", true), ("[X] ", true)]
            .into_iter()
            .find_map(|(mark, done)| {
                head.strip_prefix(mark).map(|rest| {
                    head = rest;
                    done
                })
            });
        let li = element(doc, node, Tag::Li, "md-item");
        let body = if let Some(done) = done {
            doc.add_class(li, "md-task");
            let mark = element(doc, li, Tag::Span, "md-box");
            doc.set_attr(mark, "role", "checkbox");
            doc.set_attr(mark, "aria-checked", if done { "true" } else { "false" });
            doc.set_attr(mark, "aria-disabled", "true");
            doc.set_attr(
                mark,
                "aria-label",
                if done {
                    text::TASK_ITEM_DONE.get()
                } else {
                    text::TASK_ITEM_OPEN.get()
                },
            );
            if done {
                doc.add_class(mark, "done");
                IconHandle::mount(Icon::Check, doc, mark);
            }
            element(doc, li, Tag::Div, "md-task-text")
        } else {
            li
        };
        let mut inner = vec![head];
        inner.extend(
            lines[at + 1..end]
                .iter()
                .map(|line| strip_indent(line, item.content)),
        );
        item_body(doc, body, &inner, depth);
        at = end;
    }
    node
}

/// An item's text goes straight into it; more blocks follow as blocks.
fn item_body(doc: &mut Document, parent: NodeId, lines: &[&str], depth: u8) {
    let mut end = 0;
    while end < lines.len()
        && !lines[end].trim().is_empty()
        && (end == 0 || !interrupts(&lines[end..]) && marker(lines[end]).is_none())
    {
        end += 1;
    }
    if end > 0 {
        let body: Vec<&str> = lines[..end].iter().map(|line| line.trim()).collect();
        inline(doc, parent, &body.join("\n"), depth);
    }
    blocks(doc, parent, &lines[end..], depth + 1);
}

fn grid(doc: &mut Document, lines: &[&str]) -> NodeId {
    let align: Vec<&str> = cells(lines[1])
        .into_iter()
        .map(|cell| match (cell.starts_with(':'), cell.ends_with(':')) {
            (true, true) => "md-center",
            (false, true) => "md-right",
            _ => "md-left",
        })
        .collect();
    let node = doc.create(Tag::Div);
    doc.add_class(node, "md-table");
    let table = element(doc, node, Tag::Table, "md-grid");
    let head = element(doc, table, Tag::Thead, "md-head");
    let body = element(doc, table, Tag::Tbody, "md-rows");
    for (at, line) in lines.iter().enumerate() {
        if at == 1 {
            continue;
        }
        let (section, tag) = if at == 0 {
            (head, Tag::Th)
        } else {
            (body, Tag::Td)
        };
        let row = element(doc, section, Tag::Tr, "md-row");
        let row_cells = cells(line);
        for (column, class) in align.iter().enumerate() {
            let cell = element(doc, row, tag, class);
            inline(doc, cell, row_cells.get(column).copied().unwrap_or(""), 0);
        }
    }
    node
}

fn allowed(url: &str) -> bool {
    ["http://", "https://", "mailto:"].iter().any(|scheme| {
        url.get(..scheme.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(scheme))
    })
}

fn run(bytes: &[u8], at: usize) -> usize {
    bytes[at..].iter().take_while(|&&b| b == bytes[at]).count()
}

/// The end of the code span that opens at `at` with `ticks` backticks.
fn code_end(bytes: &[u8], at: usize, ticks: usize) -> Option<usize> {
    let mut i = at + ticks;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let found = run(bytes, i);
            if found == ticks {
                return Some(i + found);
            }
            i += found;
        } else {
            i += 1;
        }
    }
    None
}

/// The bracket that closes the one at `at`.
fn closing(bytes: &[u8], at: usize, open: u8, close: u8) -> Option<usize> {
    let mut depth = 0_usize;
    let mut i = at;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 1,
            b if b == open => depth += 1,
            b if b == close => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// `[label](url)` at `at`: the label, the address and the end.
fn link_at(source: &str, at: usize) -> Option<(&str, &str, usize)> {
    let bytes = source.as_bytes();
    let label_end = closing(bytes, at, b'[', b']')?;
    if bytes.get(label_end + 1) != Some(&b'(') {
        return None;
    }
    let url_end = closing(bytes, label_end + 1, b'(', b')')?;
    let url = source[label_end + 2..url_end].split_whitespace().next()?;
    Some((&source[at + 1..label_end], url, url_end + 1))
}

/// A bare address at `at`: up to a space or a character outside ASCII, which
/// in Chinese text follows without one.
fn address(source: &str, at: usize) -> &str {
    let rest = &source[at..];
    let end = rest
        .find(|c: char| !c.is_ascii() || c.is_ascii_whitespace() || "<>\"`".contains(c))
        .unwrap_or(rest.len());
    let mut url = rest[..end].trim_end_matches(['.', ',', ';', ':', '!', '?', '*', '_', '~']);
    while url.ends_with(')') && url.matches('(').count() < url.matches(')').count() {
        url = &url[..url.len() - 1];
    }
    url
}

/// The closer of the emphasis `delimiter` that opened before `from`.
fn closer(source: &str, from: usize, delimiter: &[u8]) -> Option<usize> {
    let bytes = source.as_bytes();
    let mark = delimiter[0];
    let mut i = from;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'`' => {
                let ticks = run(bytes, i);
                i = code_end(bytes, i, ticks).unwrap_or(i + ticks);
            }
            b if b == mark => {
                let found = run(bytes, i);
                // A single mark does not close on a pair that opens its own.
                let fits = found >= delimiter.len() && !(delimiter.len() == 1 && found == 2);
                let after = source[i + found..].chars().next();
                if fits
                    && i > from
                    && !bytes[i - 1].is_ascii_whitespace()
                    && !(mark == b'_' && after.is_some_and(char::is_alphanumeric))
                {
                    return Some(i + found - delimiter.len());
                }
                i += found;
            }
            _ => i += 1,
        }
    }
    None
}

fn anchor(doc: &mut Document, parent: NodeId, url: &str) -> NodeId {
    let link = doc.mount_component::<Link>(parent, Link::default().href(url));
    doc.add_class(link, "md-link");
    link
}

/// The text of one block with its code, links and emphasis.
fn inline(doc: &mut Document, parent: NodeId, source: &str, depth: u8) {
    if depth >= DEPTH {
        doc.append_text(parent, source);
        return;
    }
    let bytes = source.as_bytes();
    let (mut plain, mut i) = (0, 0);
    // Writes the plain text before `to` and goes on at `next`.
    let flush = |doc: &mut Document, plain: usize, to: usize| {
        if to > plain {
            doc.append_text(parent, &source[plain..to]);
        }
    };
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if bytes.get(i + 1).is_some_and(u8::is_ascii_punctuation) => {
                flush(doc, plain, i);
                plain = i + 1;
                i += 2;
            }
            b'`' => {
                let ticks = run(bytes, i);
                let Some(end) = code_end(bytes, i, ticks) else {
                    i += ticks;
                    continue;
                };
                flush(doc, plain, i);
                let mut code = &source[i + ticks..end - ticks];
                if code.len() > 1 && code.starts_with(' ') && code.ends_with(' ') {
                    code = &code[1..code.len() - 1];
                }
                text_element(doc, parent, Tag::Code, "md-inline", code);
                (plain, i) = (end, end);
            }
            b'[' => match link_at(source, i) {
                Some((label, url, end)) if allowed(url) => {
                    // The `!` of an image goes: nothing from outside loads.
                    let image = i > plain && bytes[i - 1] == b'!';
                    flush(doc, plain, i - usize::from(image));
                    let link = anchor(doc, parent, url);
                    inline(
                        doc,
                        link,
                        if label.is_empty() { url } else { label },
                        depth + 1,
                    );
                    (plain, i) = (end, end);
                }
                _ => i += 1,
            },
            b'<' => {
                let url = address(source, i + 1);
                let end = i + 1 + url.len();
                if allowed(url) && bytes.get(end) == Some(&b'>') {
                    flush(doc, plain, i);
                    let link = anchor(doc, parent, url);
                    doc.append_text(link, url);
                    (plain, i) = (end + 1, end + 1);
                } else {
                    i += 1;
                }
            }
            b'h' | b'H' if i == 0 || !bytes[i - 1].is_ascii_alphanumeric() => {
                let url = address(source, i);
                if allowed(url) && url.find("://").is_some_and(|at| url.len() > at + 3) {
                    flush(doc, plain, i);
                    let link = anchor(doc, parent, url);
                    doc.append_text(link, url);
                    (plain, i) = (i + url.len(), i + url.len());
                } else {
                    i += 1;
                }
            }
            mark @ (b'*' | b'_' | b'~') => {
                let found = run(bytes, i);
                let width = found.min(2);
                let opens = (mark != b'~' || width == 2)
                    && source[i + found..]
                        .chars()
                        .next()
                        .is_some_and(|c| !c.is_whitespace())
                    && !(mark == b'_'
                        && source[..i]
                            .chars()
                            .next_back()
                            .is_some_and(char::is_alphanumeric));
                let end = opens
                    .then(|| closer(source, i + width, &bytes[i..i + width]))
                    .flatten();
                let Some(end) = end else {
                    i += found;
                    continue;
                };
                flush(doc, plain, i);
                let tag = match (mark, width) {
                    (b'~', _) => Tag::Del,
                    (_, 2) => Tag::Strong,
                    _ => Tag::Em,
                };
                let node = doc.create(tag);
                doc.append(parent, node);
                inline(doc, node, &source[i + width..end], depth + 1);
                (plain, i) = (end + width, end + width);
            }
            _ => i += 1,
        }
    }
    flush(doc, plain, bytes.len());
}

#[cfg(test)]
mod tests {
    use brayer::{kit, theme, ui::Document};

    use super::*;

    fn outline(doc: &Document, node: NodeId, out: &mut String) {
        let Some(tag) = doc.node(node).tag() else {
            out.push_str(&doc.text_content(node));
            return;
        };
        out.push('<');
        out.push_str(tag.name());
        out.push('>');
        for &child in doc.children(node) {
            outline(doc, child, out);
        }
        out.push_str("</>");
    }

    fn rendered(source: &str) -> String {
        let mut doc = Document::new();
        kit::install(&mut doc, &[&theme::GEIST]);
        let body = doc.body();
        let mut markdown = Markdown::mount(&mut doc, body);
        markdown.set(&mut doc, source);
        let mut out = String::new();
        for &child in doc.children(markdown.host) {
            outline(&doc, child, &mut out);
        }
        out
    }

    #[test]
    fn blocks_become_their_elements() {
        assert_eq!(rendered("## 标题 *一*"), "<h2>标题 <em>一</></>");
        assert_eq!(
            rendered("- 甲\n- **乙**\n  - 丙"),
            "<ul><li>甲</><li><strong>乙</><ul><li>丙</></></></>"
        );
        assert_eq!(rendered("2. 甲\n3. 乙"), "<ol><li>甲</><li>乙</></>");
        assert_eq!(
            rendered("> 引用 `a*b`"),
            "<blockquote><p>引用 <code>a*b</></></>"
        );
        assert_eq!(
            rendered("```rust\nlet a = **1**;\n```\n尾巴"),
            "<pre><code>let a = **1**;</></><p>尾巴</>"
        );
        assert_eq!(
            rendered("| a | b |\n|---|--:|\n| 1 | 2 |"),
            "<div><table><thead><tr><th>a</><th>b</></></><tbody><tr><td>1</><td>2</></></></></>"
        );
        assert_eq!(
            rendered("一段\n\n---\n~~删~~"),
            "<p>一段</><hr></><p><del>删</></>"
        );
    }

    #[test]
    fn outside_text_stays_text() {
        assert_eq!(
            rendered("<img src=x> [点我](javascript:alert(1)) snake_case_name"),
            "<p><img src=x> [点我](javascript:alert(1)) snake_case_name</>"
        );
        assert_eq!(
            rendered("见 [文档](https://a.dev/x) 和 https://b.dev/y。"),
            "<p>见 <a>文档</> 和 <a>https://b.dev/y</>。</>"
        );
    }

    #[test]
    fn comments_show_only_as_code() {
        assert_eq!(
            rendered("<!-- delivery:d-3 -->\n甲\n<!-- 一\n二 -->\n乙"),
            "<p>甲</><p>乙</>"
        );
        assert_eq!(rendered("> <!-- 一 -->\n> 甲"), "<blockquote><p>甲</></>");
        assert_eq!(
            rendered("```\n<!-- 一 -->\n```"),
            "<pre><code><!-- 一 --></></>"
        );
        assert_eq!(rendered("<!-- 没写完"), "<p><!-- 没写完</>");
    }

    #[test]
    fn a_streamed_text_keeps_its_earlier_blocks() {
        let mut doc = Document::new();
        kit::install(&mut doc, &[&theme::GEIST]);
        let body = doc.body();
        let mut markdown = Markdown::mount(&mut doc, body);
        markdown.set(&mut doc, "第一段\n\n第二");
        let before = doc.children(markdown.host).to_vec();
        markdown.set(&mut doc, "第一段\n\n第二段");
        let after = doc.children(markdown.host).to_vec();
        assert_eq!(after[0], before[0]);
        assert_eq!(doc.text_content(after[1]), "第二段");
        assert_eq!(after.len(), 2);
    }
}
