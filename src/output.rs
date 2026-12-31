//! What a tool call gave, drawn as what it is: a change as a diff, a file as
//! highlighted code, a command's output with its terminal colors.

use brayer::ui::{Document, NodeId, Tag};

use crate::{
    markdown::{Markdown, fenced},
    ui::{element, text_element},
};

/// How an output reads best.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Form {
    Diff,
    Document,
    Terminal,
}

/// The form of a tool's `output`, and its Markdown unless it is terminal text.
pub fn read(kind: &str, output: &str, locations: &[String]) -> (Form, String) {
    if is_diff(kind, output) {
        return (Form::Diff, fenced("diff", &with_paths(output)));
    }
    // An agent may answer in Markdown, its output in a fence. A long one lost
    // its start and with it the opening.
    if output.trim_start().starts_with("```") {
        return (Form::Document, output.to_owned());
    }
    let output = match output.strip_prefix('…') {
        Some(cut) => cut.trim_end().strip_suffix("```").unwrap_or(output),
        None => output,
    };
    match kind {
        "read" => {
            let lang = locations.first().map_or("", |path| extension(path));
            (Form::Document, fenced(lang, output))
        }
        "think" | "fetch" => (Form::Document, output.to_owned()),
        _ => match pretty_json(output) {
            Some(json) => (Form::Document, fenced("json", &json)),
            None => (Form::Terminal, output.to_owned()),
        },
    }
}

pub fn draw(doc: &mut Document, parent: NodeId, (form, text): &(Form, String)) {
    match form {
        Form::Diff | Form::Document => Markdown::mount(doc, parent).set(doc, text),
        Form::Terminal => {
            let pre = element(doc, parent, Tag::Pre, "task-pre");
            terminal(doc, pre, text);
        }
    }
}

/// Whether a tool's output reads as a diff.
fn is_diff(kind: &str, output: &str) -> bool {
    output.starts_with("@@ ")
        || output.contains("\n@@ ")
        || (kind == "edit" && output.lines().any(|line| line.starts_with(['+', '-'])))
}

/// How many lines a change added and removed; none when `output` is no diff.
pub fn changed_lines(kind: &str, output: &str) -> (usize, usize) {
    if !is_diff(kind, output) {
        return (0, 0);
    }
    output.lines().fold((0, 0), |(added, removed), line| {
        if line.starts_with('+') && !line.starts_with("+++ ") {
            (added + 1, removed)
        } else if line.starts_with('-') && !line.starts_with("--- ") {
            (added, removed + 1)
        } else {
            (added, removed)
        }
    })
}

/// The diff with the bare path before each file's lines as a header of its own.
fn with_paths(output: &str) -> String {
    let lines: Vec<&str> = output.lines().collect();
    let mut out = String::with_capacity(output.len() + 64);
    for (at, line) in lines.iter().enumerate() {
        let bare = !line.is_empty() && !line.starts_with(['+', '-', '@', ' ', '\\']);
        let changes = lines
            .get(at + 1)
            .is_some_and(|next| next.starts_with(['+', '-']) && !next.starts_with("--- "));
        if bare && changes {
            out.push_str("--- ");
            out.push_str(line);
            out.push_str("\n+++ ");
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// The extension of `path`, which may end in `:line`; it names the language.
pub fn extension(path: &str) -> &str {
    let path = match path.rsplit_once(':') {
        Some((path, line)) if line.bytes().all(|b| b.is_ascii_digit()) => path,
        _ => path,
    };
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    name.rsplit_once('.').map_or("", |(_, extension)| extension)
}

fn pretty_json(output: &str) -> Option<String> {
    if !output.trim_start().starts_with(['{', '[']) {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(output).ok()?;
    serde_json::to_string_pretty(&value).ok()
}

/// The last `count` lines of a terminal's `output` that say something, plain.
pub fn tail(output: &str, count: usize) -> String {
    let mut lines: Vec<String> = Vec::with_capacity(count);
    for line in output.lines().rev() {
        let line: String = runs(line).into_iter().map(|(_, text)| text).collect();
        if line.trim().is_empty() || line.starts_with("```") {
            continue;
        }
        lines.push(line);
        if lines.len() == count {
            break;
        }
    }
    lines.reverse();
    lines.join("\n")
}

/// How a run of terminal text looks: a color of the first eight, and weight.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Look {
    color: Option<u8>,
    bold: bool,
    dim: bool,
}

const COLORS: [&str; 8] = [
    "term-0", "term-1", "term-2", "term-3", "term-4", "term-5", "term-6", "term-7",
];

impl Look {
    /// Takes the parameters of one `ESC[…m`.
    fn take(&mut self, parameters: &str) {
        let mut codes = parameters.split([';', ':']).map(|n| n.parse().unwrap_or(0));
        while let Some(code) = codes.next() {
            match code {
                0 => *self = Self::default(),
                1 => self.bold = true,
                2 => self.dim = true,
                22 => (self.bold, self.dim) = (false, false),
                30..=37 => self.color = Some(code as u8 - 30),
                90..=97 => self.color = Some(code as u8 - 90),
                39 => self.color = None,
                // A color out of a larger palette; the text keeps its own.
                38 | 48 => match codes.next() {
                    Some(5) => drop(codes.next()),
                    Some(2) => drop(codes.nth(2)),
                    _ => {}
                },
                _ => {}
            }
        }
    }
}

/// Terminal text as runs of one look each. Sequences other than colors go, and
/// so does what a carriage return wrote over.
fn runs(text: &str) -> Vec<(Look, String)> {
    let mut runs: Vec<(Look, String)> = vec![(Look::default(), String::new())];
    let mut look = Look::default();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                Some('[') => {
                    let mut parameters = String::new();
                    let end = chars.by_ref().find(|&c| {
                        let end = ('@'..='~').contains(&c);
                        if !end {
                            parameters.push(c);
                        }
                        end
                    });
                    if end == Some('m') {
                        look.take(&parameters);
                    }
                }
                // A title or a link: up to the bell or `ESC \`.
                Some(']') => {
                    while let Some(c) = chars.next() {
                        if c == '\u{7}' || c == '\u{1b}' && chars.next_if_eq(&'\\').is_some() {
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\r' if chars.peek().is_some_and(|&next| next != '\n') => {
                while let Some((_, run)) = runs.last_mut() {
                    if let Some(at) = run.rfind('\n') {
                        run.truncate(at + 1);
                        break;
                    }
                    if runs.len() == 1 {
                        runs[0].1.clear();
                        break;
                    }
                    runs.pop();
                }
            }
            '\n' | '\t' => push(&mut runs, look, c),
            c if c.is_control() => {}
            c => push(&mut runs, look, c),
        }
    }
    runs.retain(|(_, text)| !text.is_empty());
    runs
}

fn push(runs: &mut Vec<(Look, String)>, look: Look, c: char) {
    match runs.last_mut() {
        Some((held, text)) if *held == look => text.push(c),
        _ => runs.push((look, c.to_string())),
    }
}

fn terminal(doc: &mut Document, pre: NodeId, text: &str) {
    for (look, text) in runs(text) {
        if look == Look::default() {
            doc.append_text(pre, &text);
            continue;
        }
        let class = look.color.map_or("", |color| COLORS[usize::from(color)]);
        let span = text_element(doc, pre, Tag::Span, class, &text);
        doc.toggle_class(span, "term-bold", look.bold);
        doc.toggle_class(span, "term-dim", look.dim);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(path: &str) -> Vec<String> {
        vec![path.to_owned()]
    }

    #[test]
    fn an_output_is_drawn_as_what_it_is() {
        let edit = "src/a b.rs\n-old\n+new\nsrc/c.rs\n+more\n";
        assert_eq!(
            read("edit", edit, &[]),
            (
                Form::Diff,
                "```diff\n--- src/a b.rs\n+++ src/a b.rs\n-old\n+new\n\
                 --- src/c.rs\n+++ src/c.rs\n+more\n```"
                    .to_owned()
            )
        );
        assert_eq!(changed_lines("edit", edit), (2, 1));
        assert_eq!(changed_lines("execute", "- a\n- b"), (0, 0));
        // A diff with headers of its own stays as it is.
        let git = "diff --git a/x b/x\nindex 1..2\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+b\n";
        assert_eq!(changed_lines("execute", git), (1, 1));
        assert_eq!(read("execute", git, &[]).1, format!("```diff\n{git}```"));

        let (form, text) = read("read", "fn main() {}", &at("/repo/src/main.rs:12"));
        assert_eq!(form, Form::Document);
        assert_eq!(text, "```rs\nfn main() {}\n```");
        assert_eq!(
            read("other", "{\"a\":1}", &[]).1,
            "```json\n{\n  \"a\": 1\n}\n```"
        );
        assert_eq!(
            read("execute", "[not json", &[]),
            (Form::Terminal, "[not json".to_owned())
        );
        // What the agent fenced is Markdown; one cut at its start is not.
        assert_eq!(
            read("execute", "```console\nok\n```", &[]).0,
            Form::Document
        );
        assert_eq!(
            read("execute", "…tail\n```", &[]),
            (Form::Terminal, "tail\n".to_owned())
        );
    }

    #[test]
    fn terminal_text_keeps_colors_and_drops_the_rest() {
        let green = Look {
            color: Some(2),
            bold: true,
            dim: false,
        };
        assert_eq!(
            runs("\u{1b}[1;32mok\u{1b}[0m done\u{1b}[K"),
            [
                (green, "ok".to_owned()),
                (Look::default(), " done".to_owned())
            ]
        );
        assert_eq!(
            runs("a\n10%\r\u{1b}[31m50%\u{1b}[0m\r100%\r\nb"),
            [(Look::default(), "a\n100%\nb".to_owned())]
        );
        assert_eq!(
            runs("\u{1b}[38;5;196mx\u{1b}[38;2;1;2;3my\u{1b}]0;title\u{7}z"),
            [(Look::default(), "xyz".to_owned())]
        );
        assert_eq!(tail("1\n2\n\n\u{1b}[32m3\u{1b}[0m\n", 2), "2\n3");
    }
}
