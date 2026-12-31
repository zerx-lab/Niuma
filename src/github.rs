//! GitHub beside the page: the pull requests, issues and Actions runs the work
//! is about, in a panel of its own at the right of the window.

use std::rc::Rc;

use brayer::{
    icons::Icon,
    kit::IconButton,
    ui::{Document, EventKind, NodeId, Tag},
    window::Wake,
};
use niuma_github::{DiffLayout, Options, Pane, Source, Target};

use crate::{
    lightbox::{self, Shot},
    panels::{self, Panel},
    shell::{Intent, Link},
    text,
    ui::element,
};

/// The mounted panel. The shell opens and closes it.
pub struct Split {
    root: NodeId,
    title: NodeId,
    expand: NodeId,
    pane: Pane,
}

impl Split {
    pub fn mount(
        doc: &mut Document,
        main: NodeId,
        link: &Link,
        source: Source,
        diff: DiffLayout,
    ) -> Self {
        let root = element(doc, main, Tag::Aside, "split");
        doc.set_attr(root, "id", "github");
        doc.set_attr(root, "aria-label", "GitHub");
        // Takes the focus a shortcut brings to the panel.
        doc.set_attr(root, "tabindex", "-1");
        let sender = link.clone();
        doc.on_capture(root, EventKind::PointerDown, move |doc, _| {
            sender.send(doc, Intent::FocusGitHub);
        });
        let sender = link.clone();
        doc.on(root, EventKind::FocusIn, move |doc, _| {
            sender.send(doc, Intent::FocusGitHub);
        });
        let frame = element(doc, root, Tag::Div, "split-frame");
        let bar = element(doc, frame, Tag::Div, "split-bar");
        let title = element(doc, bar, Tag::Div, "split-title");
        doc.set_attr(title, "id", "github-title");
        let button = |doc: &mut Document, id: &'static str, icon, label, intent: Intent| {
            let node = doc.mount_component::<IconButton>(
                bar,
                IconButton::default().icon(icon).label(label).title(label),
            );
            doc.set_attr(node, "id", id);
            let link = link.clone();
            doc.on(node, EventKind::Click, move |doc, _| {
                link.send(doc, intent.clone());
            });
            node
        };
        let expand = button(
            doc,
            "github-expand",
            Icon::Expand,
            text::GITHUB_EXPAND.get(),
            Intent::ExpandGitHub,
        );
        button(
            doc,
            "github-close",
            Icon::X,
            text::GITHUB_CLOSE.get(),
            Intent::CloseGitHub,
        );
        let body = element(doc, frame, Tag::Div, "split-body");
        panels::mount_grip(doc, root, link, Panel::GitHub);

        let (opens, changes, diffs) = (link.clone(), link.clone(), link.clone());
        let pane = Pane::mount(
            doc,
            body,
            Options {
                source,
                locale: text::locale,
                open_url: Box::new(move |doc, url| {
                    opens.send(doc, Intent::Browse(url.to_owned()));
                }),
                changed: Box::new(move |doc| changes.send(doc, Intent::GitHubChanged)),
                diff,
                diff_changed: Box::new(move |doc, diff| {
                    diffs.send(doc, Intent::GitHubDiff(diff));
                }),
                open_image: Rc::new(|doc, name, picture| {
                    if let Some(shot) = Shot::of_picture(name, picture) {
                        lightbox::open(doc, shot);
                    }
                }),
            },
        );
        Self {
            root,
            title,
            expand,
            pane,
        }
    }

    /// Brings the keyboard into the panel.
    pub fn take_focus(&self, doc: &mut Document) {
        doc.focus(self.root);
    }

    pub fn connect(&self, wake: Wake) {
        self.pane.connect(wake);
    }

    pub fn open(&self, doc: &mut Document, target: Target) {
        self.pane.open(doc, target);
        self.name(doc);
    }

    pub fn close(&self, doc: &mut Document) {
        self.pane.clear(doc);
    }

    /// The page shown; none while the panel is closed.
    pub fn target(&self) -> Option<Target> {
        self.pane.target()
    }

    /// Takes the answers that landed.
    pub fn refresh(&self, doc: &mut Document) {
        self.pane.refresh(doc);
    }

    /// Writes what the page is called.
    pub fn name(&self, doc: &mut Document) {
        doc.set_text(self.title, &self.pane.title());
    }

    /// Says what the button does next.
    pub fn show_expanded(&self, doc: &mut Document, expanded: bool) {
        let (icon, label) = if expanded {
            (Icon::Shrink, text::GITHUB_SHRINK.get())
        } else {
            (Icon::Expand, text::GITHUB_EXPAND.get())
        };
        doc.patch_component::<IconButton>(
            self.expand,
            IconButton::default().icon(icon).label(label).title(label),
        );
    }
}

/// A pull request, an issue or a run named somewhere in a text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reference {
    pub url: String,
    /// `owner/name#12`; a run has its number's place taken by its id.
    pub label: String,
    number: String,
}

impl Reference {
    /// The issue or pull request `owner/name#12`.
    pub fn of_key(key: &str) -> Option<Self> {
        let (repo, number) = key.split_once('#')?;
        let (owner, name) = repo.split_once('/')?;
        let plain = |part: &str| !part.is_empty() && !part.contains(['/', ':', ' ']);
        (plain(owner) && plain(name) && is_number(number)).then(|| Self {
            // GitHub sends a pull request's number on to its own page.
            url: format!("https://github.com/{repo}/issues/{number}"),
            label: key.to_owned(),
            number: number.to_owned(),
        })
    }

    /// The page at `path`, what follows `https://github.com/`.
    fn of_path(path: &str) -> Option<Self> {
        let mut parts = path.split(['/', '?', '#']);
        let (owner, name) = (parts.next()?, parts.next()?);
        let (kind, number) = match (parts.next()?, parts.next()?) {
            (kind @ ("pull" | "issues"), number) => (kind, number),
            ("actions", "runs") => ("actions/runs", parts.next()?),
            _ => return None,
        };
        if owner.is_empty() || name.is_empty() || !is_number(number) {
            return None;
        }
        let label = if kind == "actions/runs" {
            format!("{owner}/{name} {}", text::github_run(number))
        } else {
            format!("{owner}/{name}#{number}")
        };
        Some(Self {
            url: format!("https://github.com/{owner}/{name}/{kind}/{number}"),
            label,
            number: number.to_owned(),
        })
    }

    /// Whether both name the same page; a pull request is an issue too.
    fn is_same(&self, other: &Self) -> bool {
        self.label.eq_ignore_ascii_case(&other.label)
    }
}

fn is_number(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

/// How many pages a task's facts name at most.
const NAMED: usize = 5;

/// The pages of GitHub a task is about: the one of its `key`, then those its
/// `texts` link to, the ones with a number of the key first.
pub fn references<'a>(
    key: Option<&str>,
    texts: impl IntoIterator<Item = &'a str>,
) -> Vec<Reference> {
    const SITE: &str = "https://github.com/";
    let mut found: Vec<Reference> = key.and_then(Reference::of_key).into_iter().collect();
    for text in texts {
        for (at, _) in text.match_indices(SITE) {
            let path = &text[at + SITE.len()..];
            let end = path
                .find(|c: char| !(c.is_ascii_alphanumeric() || "-_./?#=&%".contains(c)))
                .unwrap_or(path.len());
            if let Some(reference) = Reference::of_path(path[..end].trim_end_matches('.'))
                && !found.iter().any(|held| held.is_same(&reference))
            {
                found.push(reference);
            }
        }
    }
    if let Some(key) = key {
        found.sort_by_key(|reference| {
            !key.split(|c: char| !c.is_ascii_digit())
                .any(|number| number == reference.number)
        });
    }
    found.truncate(NAMED);
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(key: Option<&str>, texts: &[&str]) -> Vec<String> {
        references(key, texts.iter().copied())
            .into_iter()
            .map(|reference| reference.label)
            .collect()
    }

    #[test]
    fn a_task_names_the_pages_it_is_about() {
        // A flow's key has no repository: the links of the task do.
        let body = "Q: 要合并吗?\nhttps://github.com/zerx-lab/fluxdown/pull/1460，\
                    见 https://github.com/zerx-lab/fluxdown/pull/1531/files。\
                    再看(https://github.com/zerx-lab/FluxDown/pull/1531).";
        assert_eq!(
            labels(Some("flow:fluxdown-pr/ask:1531@63bce2d2b0"), &[body]),
            ["zerx-lab/fluxdown#1531", "zerx-lab/fluxdown#1460"]
        );
        // The key of an issue is one by itself, and its link is no second one.
        assert_eq!(
            labels(Some("o/r#7"), &["https://github.com/o/r/issues/7"]),
            ["o/r#7"]
        );
        assert_eq!(
            labels(
                None,
                &["https://github.com/o/r https://github.com/o/r/pulls"]
            ),
            [""; 0]
        );
    }

    #[test]
    fn a_run_is_one_of_them() {
        let found = references(
            None,
            ["[CI](https://github.com/o/r/actions/runs/42/job/7?pr=1)"],
        );
        assert_eq!(found[0].url, "https://github.com/o/r/actions/runs/42");
    }
}
