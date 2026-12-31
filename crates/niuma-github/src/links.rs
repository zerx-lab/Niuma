//! Web addresses written bare in prose.
//!
//! The Markdown parser links one only after a space or an opening
//! parenthesis, and lets it run on to the next space. Chinese has no spaces:
//! `见：https://github.com/o/r/pull/1，然后` is no link to it, and with a space
//! before the address the link takes the rest of the sentence along, markup
//! and all. So [`end_addresses`] ends the ones the parser would find before it
//! reads the source, and [`draw_prose`] links those it left in the prose.

use std::{borrow::Cow, ops::Range};

use stencil_ui::{Document, NodeId, Tag};

use crate::github::Target;

/// Markdown `source` with angle brackets around each bare address the parser
/// would take the words after it into; code stays as it is.
pub fn end_addresses(source: &str) -> Cow<'_, str> {
    let bytes = source.as_bytes();
    let mut out = String::new();
    let (mut copied, mut at) = (0, 0);
    while at < bytes.len() {
        if (at == 0 || bytes[at - 1] == b'\n')
            && let Some(end) = fence_end(source, at)
        {
            at = end;
            continue;
        }
        match bytes[at] {
            b'`' => at = code_end(source, at),
            b'h' if starts_link(&source[..at]) => {
                let Some(len) = address_len(&source[at..]) else {
                    at += 1;
                    continue;
                };
                let end = at + len;
                let runs_on = source[end..]
                    .chars()
                    .take_while(|&c| !c.is_whitespace() && c != '<')
                    .any(|c| !c.is_ascii() || c == '`');
                if runs_on {
                    out.push_str(&source[copied..at]);
                    out.push('<');
                    out.push_str(&source[at..end]);
                    out.push('>');
                    copied = end;
                }
                at = end;
            }
            _ => at += 1,
        }
    }
    if copied == 0 {
        return Cow::Borrowed(source);
    }
    out.push_str(&source[copied..]);
    Cow::Owned(out)
}

/// Whether the parser takes an address after `before` for a link of its own,
/// not for the target of one.
fn starts_link(before: &str) -> bool {
    !before.ends_with("](")
        && before
            .chars()
            .next_back()
            .is_none_or(|c| c.is_whitespace() || matches!(c, '*' | '_' | '~' | '('))
}

/// Where the code fence that opens on the line at `start` ends; none when
/// none does.
fn fence_end(source: &str, start: usize) -> Option<usize> {
    let marks = |line: &str| {
        let line = line.trim_start_matches([' ', '\t', '>']);
        let mark = line.chars().next().filter(|c| matches!(c, '`' | '~'))?;
        let rest = line.trim_start_matches(mark);
        let count = line.len() - rest.len();
        (count >= 3).then(|| (mark, count, rest.trim().to_owned()))
    };
    let mut lines = source[start..].split_inclusive('\n');
    let first = lines.next()?;
    let (mark, count, info) = marks(first)?;
    if mark == '`' && info.contains('`') {
        return None;
    }
    let mut end = start + first.len();
    for line in lines {
        end += line.len();
        if marks(line).is_some_and(|(m, n, rest)| m == mark && n >= count && rest.is_empty()) {
            break;
        }
    }
    Some(end)
}

/// Where the code span that opens with the backticks at `start` ends; after
/// them when nothing closes it in its paragraph.
fn code_end(source: &str, start: usize) -> usize {
    let run = |text: &str| text.len() - text.trim_start_matches('`').len();
    let count = run(&source[start..]);
    let inside = start + count;
    let paragraph = source[inside..]
        .find("\n\n")
        .map_or(source.len(), |len| inside + len);
    let mut at = inside;
    while let Some(next) = source[at..paragraph].find('`') {
        let closing = run(&source[at + next..paragraph]);
        at += next + closing;
        if closing == count {
            return at;
        }
    }
    inside
}

/// Appends prose `text` to `el`, its bare web addresses as links and what is
/// between them through `plain`.
pub fn draw_prose(
    doc: &mut Document,
    el: NodeId,
    text: &str,
    plain: &dyn Fn(&mut Document, NodeId, &str),
) {
    if doc.closest(el, "a,.ilink").is_some() {
        plain(doc, el, text);
        return;
    }
    let mut drawn = 0;
    for Range { start, end } in addresses(text) {
        if start > drawn {
            plain(doc, el, &text[drawn..start]);
        }
        let address = &text[start..end];
        let link = doc.create(Tag::A);
        doc.append(el, link);
        doc.set_attr(link, "href", address.to_owned());
        doc.set_attr(link, "title", address.to_owned());
        doc.append_text(link, address);
        drawn = end;
    }
    if drawn < text.len() {
        plain(doc, el, &text[drawn..]);
    }
}

/// Where the web addresses in `text` are.
fn addresses(text: &str) -> Vec<Range<usize>> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(at) = text[from..].find("http") {
        let start = from + at;
        let starts_word = !text[..start].ends_with(|c: char| c.is_ascii_alphanumeric());
        from = match address_len(&text[start..]).filter(|_| starts_word) {
            Some(len) => {
                found.push(start..start + len);
                start + len
            }
            None => start + "http".len(),
        };
    }
    found
}

/// How long the web address `text` starts with is, without the punctuation of
/// the sentence around it.
fn address_len(text: &str) -> Option<usize> {
    let scheme = ["https://", "http://"]
        .into_iter()
        .find(|scheme| text.starts_with(scheme))?
        .len();
    let end = text
        .find(|c: char| {
            c.is_whitespace() || matches!(c, '<' | '>' | '"' | '`') || is_wide_punctuation(c)
        })
        .unwrap_or(text.len());
    let mut address = &text[..end];
    // Words written right after a page's number are not part of its address.
    if let Some(wide) = address.find(|c: char| !c.is_ascii())
        && address[..wide].ends_with(|c: char| c.is_ascii_alphanumeric())
        && Target::parse(&address[..wide]).is_some()
    {
        address = &address[..wide];
    }
    loop {
        let unopened = |open: char, close: char| {
            address.matches(close).count() > address.matches(open).count()
        };
        let trims = match address.chars().next_back()? {
            '.' | ',' | ':' | ';' | '!' | '?' | '\'' | '*' | '_' | '~' => true,
            ')' => unopened('(', ')'),
            ']' => unopened('[', ']'),
            _ => false,
        };
        if !trims {
            break;
        }
        address = &address[..address.len() - 1];
    }
    (address.len() > scheme).then_some(address.len())
}

/// Whether `c` is punctuation of Chinese or Japanese text, or a dash, quote
/// or ellipsis that no address has unescaped.
const fn is_wide_punctuation(c: char) -> bool {
    matches!(
        c,
        '\u{2010}'..='\u{2027}'
            | '\u{3000}'..='\u{303f}'
            | '\u{ff00}'..='\u{ff0f}'
            | '\u{ff1a}'..='\u{ff20}'
            | '\u{ff3b}'..='\u{ff40}'
            | '\u{ff5b}'..='\u{ff65}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(text: &str) -> Vec<&str> {
        addresses(text).into_iter().map(|at| &text[at]).collect()
    }

    #[test]
    fn an_address_ends_where_the_sentence_goes_on() {
        const PULL: &str = "https://github.com/o/r/pull/15";
        for text in [
            format!("PR：{PULL}，head"),
            format!("PR:{PULL}, head"),
            format!("见{PULL}。"),
            format!("（{PULL}）"),
            format!("({PULL})."),
            format!("[{PULL}]"),
            format!("「{PULL}」"),
            format!("{PULL}的改动"),
            PULL.to_owned(),
        ] {
            assert_eq!(found(&text), [PULL], "{text}");
        }
        assert_eq!(
            found("https://a.dev/x，https://b.dev/y_z(1)；http://c.dev"),
            ["https://a.dev/x", "https://b.dev/y_z(1)", "http://c.dev"]
        );
    }

    #[test]
    fn an_address_keeps_the_letters_of_its_path() {
        assert_eq!(
            found("见 https://zh.wikipedia.org/wiki/牛马。"),
            ["https://zh.wikipedia.org/wiki/牛马"]
        );
        assert_eq!(
            found("https://github.com/o/r/blob/main/文档.md"),
            ["https://github.com/o/r/blob/main/文档.md"]
        );
    }

    #[test]
    fn an_address_that_would_run_on_is_ended_outside_code() {
        for (source, ended) in [
            (
                "见 https://a.dev/x，`46aed54`",
                "见 <https://a.dev/x>，`46aed54`",
            ),
            ("https://a.dev/x`y`", "<https://a.dev/x>`y`"),
            (
                "**https://a.dev/x**，**乙**",
                "**<https://a.dev/x>**，**乙**",
            ),
            (
                "```sh\ncurl https://a.dev/x，\n```\nhttps://a.dev/x。",
                "```sh\ncurl https://a.dev/x，\n```\n<https://a.dev/x>。",
            ),
            ("` ``\nhttps://a.dev/x。", "` ``\n<https://a.dev/x>。"),
        ] {
            assert_eq!(end_addresses(source), ended);
        }
        for source in [
            "https://a.dev/x, (https://a.dev/x). <https://a.dev/x>，",
            "[甲](https://a.dev/x，y) 见：https://a.dev/x，乙",
            "`curl https://a.dev/x，` ``a ` https://a.dev/x，``",
            "~~~\n```\nhttps://a.dev/x，",
            "> ```\n> https://a.dev/x，\n> ```",
        ] {
            assert!(
                matches!(end_addresses(source), Cow::Borrowed(_)),
                "{source}"
            );
        }
    }

    #[test]
    fn what_only_looks_like_one_is_none() {
        assert_eq!(found("http https:// xhttps://a.dev https://，"), [""; 0]);
    }
}
