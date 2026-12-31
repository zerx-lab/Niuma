//! Documents of the data folder: `---`, one `key: value` line per field,
//! `---`, then the body. See the Data folder section of
//! `docs/architecture.md`.

use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Map, Value};

#[derive(Debug, thiserror::Error)]
pub enum DocError {
    #[error("the document does not start with `---`")]
    Open,
    #[error("the front matter has no closing `---`")]
    Unclosed,
    #[error("the front matter line `{0}` has no `:`")]
    Line(String),
    #[error("`{0}` cannot be written as a field name")]
    Key(String),
    #[error("only a struct or a map can be a document's fields")]
    NotFields,
    #[error("the fields do not fit: {0}")]
    Fields(#[from] serde_json::Error),
}

/// Reads a document into its fields and its body. CRLF line ends are read as
/// LF.
pub fn parse<T: DeserializeOwned>(text: &str) -> Result<(T, String), DocError> {
    let (fields, body) = split(text)?;
    Ok((serde_json::from_value(Value::Object(fields))?, body))
}

/// The fields of a document before they are given a type.
pub(crate) fn split(text: &str) -> Result<(Map<String, Value>, String), DocError> {
    let mut rest = text;
    if next_line(&mut rest).map(str::trim_end) != Some("---") {
        return Err(DocError::Open);
    }
    let mut fields = Map::new();
    loop {
        let line = next_line(&mut rest).ok_or(DocError::Unclosed)?;
        if line.trim_end() == "---" {
            break;
        }
        if line.trim().is_empty() {
            continue;
        }
        let (key, value) = line
            .split_once(':')
            .ok_or_else(|| DocError::Line(line.to_owned()))?;
        let value = value.trim();
        let value = json_of(value).unwrap_or_else(|| Value::String(value.to_owned()));
        fields.insert(key.trim().to_owned(), value);
    }
    // The one blank line `render` puts before the body is not part of it.
    let body = rest
        .strip_prefix("\r\n")
        .or_else(|| rest.strip_prefix('\n'))
        .unwrap_or(rest);
    let body = if body.contains('\r') {
        body.replace("\r\n", "\n")
    } else {
        body.to_owned()
    };
    Ok((fields, body))
}

/// Writes a document. Null fields and empty lists and maps are left out.
pub fn render<T: Serialize>(meta: &T, body: &str) -> Result<String, DocError> {
    let Value::Object(fields) = serde_json::to_value(meta)? else {
        return Err(DocError::NotFields);
    };
    let mut text = String::from("---\n");
    for (key, value) in &fields {
        match value {
            Value::Null => continue,
            Value::Array(items) if items.is_empty() => continue,
            Value::Object(entries) if entries.is_empty() => continue,
            _ => {}
        }
        if key.is_empty() || key.trim() != key || key.contains([':', '\n', '\r']) {
            return Err(DocError::Key(key.clone()));
        }
        text.push_str(key);
        text.push_str(": ");
        match value {
            Value::String(string) if reads_back_bare(string) => text.push_str(string),
            other => text.push_str(&serde_json::to_string(other)?),
        }
        text.push('\n');
    }
    text.push_str("---\n");
    if !body.is_empty() {
        text.push('\n');
        text.push_str(body);
    }
    Ok(text)
}

/// The JSON a value stands for; none means the value is a plain string. `null`
/// is plain text, because a field without a value is left out instead.
fn json_of(value: &str) -> Option<Value> {
    serde_json::from_str(value)
        .ok()
        .filter(|json: &Value| !json.is_null())
}

fn reads_back_bare(string: &str) -> bool {
    string.trim() == string && !string.contains(['\n', '\r']) && json_of(string).is_none()
}

fn next_line<'a>(rest: &mut &'a str) -> Option<&'a str> {
    if rest.is_empty() {
        return None;
    }
    let text: &'a str = rest;
    let (line, tail) = text.split_once('\n').unwrap_or((text, ""));
    *rest = tail;
    Some(line.strip_suffix('\r').unwrap_or(line))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use jiff::Timestamp;
    use serde_json::json;

    use super::*;
    use crate::model::{
        AnsweredBy, DecisionKind, DecisionMeta, Priority, Ruling, SessionRef, Source, TaskMeta,
        Trust, Verdict, Wait, WaitReason,
    };

    fn at(second: i64) -> Timestamp {
        Timestamp::from_second(second).expect("a second in range")
    }

    fn text(value: &str) -> Option<String> {
        Some(value.to_owned())
    }

    fn task_meta() -> TaskMeta {
        TaskMeta {
            id: "T-M0007".to_owned(),
            title: "true".to_owned(),
            project: text("12"),
            member: "lead".to_owned(),
            source: Source::Webhook("github".to_owned()),
            trust: Trust::Public,
            priority: Priority::Urgent,
            created: at(1_800_000_000),
            updated: at(1_800_000_060),
            repo: text(" padded "),
            thread_key: text("o/name#12"),
            branch: text("[x]"),
            runtime: text("null"),
            host: text("-1.5e3"),
            requires: vec!["a|b".to_owned(), "gpu".to_owned()],
            heavy: true,
            depth: 2,
            parent: text("{}"),
            children: vec!["T-0002".to_owned()],
            follows: text("\"quoted\""),
            decision: text("[]"),
            gate_override: text("---"),
            claimed_by: text("\u{3000}全角空格"),
            started: Some(at(1_800_000_010)),
            finished: Some(at(1_800_000_050)),
            not_before: Some(at(1_800_000_090)),
            wait: Some(Wait {
                reason: WaitReason::Ci,
                on: "两行\n\"引号\"".to_owned(),
                until: Some(at(1_800_003_600)),
                check: text("gh run watch 1"),
            }),
            attempt: 1,
            stalls: 2,
            wakes: 3,
            session: Some(SessionRef {
                runtime: "claude".to_owned(),
                id: "42".to_owned(),
                host: "mac".to_owned(),
                cwd: "/tmp/a b".to_owned(),
            }),
            model: text("line one\nline two"),
            effort: text("high"),
            model_pin: text("opus"),
            effort_pin: text("max"),
            account: text("cr\rinside"),
            summary: text(""),
            extra: BTreeMap::from([
                ("new_flag".to_owned(), json!(false)),
                ("new_count".to_owned(), json!(3.5)),
                ("new_text".to_owned(), json!("false")),
                ("new_shape".to_owned(), json!({"a": [1, "2"]})),
                ("new_words".to_owned(), json!("key: value")),
            ]),
        }
    }

    #[test]
    fn task_meta_round_trip() {
        let meta = task_meta();
        let body = "\nRequest\n\n---\n\n## Run\n\ndone";
        let document = render(&meta, body).expect("renders");
        let (read, read_body): (TaskMeta, String) = parse(&document).expect("parses");
        assert_eq!(read, meta);
        assert_eq!(read_body, body);
    }

    #[test]
    fn awkward_titles_stay_strings() {
        let titles = [
            "true",
            "false",
            "12",
            "1e400",
            "[x]",
            "[1]",
            "{\"a\":1}",
            "null",
            "\"q\"",
            "\"open",
            "",
            " lead",
            "trail\t",
            "two\nlines",
            "two\r\nlines",
            "a: b",
            "---",
        ];
        for title in titles {
            let mut meta = task_meta();
            meta.title = title.to_owned();
            let document = render(&meta, "").expect("renders");
            let (read, body): (TaskMeta, String) = parse(&document).expect("parses");
            assert_eq!(read.title, title);
            assert_eq!(body, "");
        }
    }

    #[test]
    fn decision_meta_round_trip() {
        let meta = DecisionMeta {
            id: "P-0003".to_owned(),
            kind: DecisionKind::Proposals,
            tasks: vec!["T-0001".to_owned(), "T-0002".to_owned()],
            project: text("null"),
            member: "lead".to_owned(),
            created: at(1_800_000_000),
            question: "做哪些？\n1. a\n2. b".to_owned(),
            options: vec!["1".to_owned(), "true".to_owned()],
            recommendation: text("1"),
            attachments: vec!["shot.png".to_owned()],
            held: true,
            shadow: Some(Verdict {
                ruling: Ruling::SentBack,
                answer: "[x]".to_owned(),
                reason: " r ".to_owned(),
                cite: "principles.md".to_owned(),
            }),
            answer: text("1,2"),
            answered_by: Some(AnsweredBy::Judge),
            answered: Some(at(1_800_000_100)),
            agreed: Some(false),
            extra: BTreeMap::from([("later".to_owned(), json!("true"))]),
        };
        let document = render(&meta, "Context\n").expect("renders");
        let (read, body): (DecisionMeta, String) = parse(&document).expect("parses");
        assert_eq!(read, meta);
        assert_eq!(body, "Context\n");
    }

    #[test]
    fn hand_written_crlf_document() {
        let document = "---\r\nid: T-0001\r\ntitle: Fix: the bug\r\nmember: dev\r\n\
            source: routine:nightly\r\ncreated: 2026-12-30T00:00:00Z\r\n\
            updated: 2026-12-30T00:00:00Z\r\nheavy: true\r\nattempt: 2\r\n\
            requires: [\"a|b\"]\r\ncolor: dark blue\r\n---\r\n\r\nfirst\r\nsecond\r\n";
        let (meta, body): (TaskMeta, String) = parse(document).expect("parses");
        assert_eq!(meta.title, "Fix: the bug");
        assert_eq!(meta.source, Source::Routine("nightly".to_owned()));
        assert!(meta.heavy);
        assert_eq!(meta.attempt, 2);
        assert_eq!(meta.requires, ["a|b"]);
        assert_eq!(meta.extra["color"], json!("dark blue"));
        assert_eq!(body, "first\nsecond\n");
    }
}
