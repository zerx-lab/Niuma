//! The task's workspace among its facts: how it stands on its machine, what
//! changed in it, and its files.

use std::{cell::RefCell, rc::Rc};

use brayer::ui::{Document, Event, EventKind, NodeId, Tag};
use jiff::Timestamp;
use niuma_core::{
    ChangedFile, FileChange, Look, Seen, TaskState, TaskView, WorkspaceKind, WorkspaceView,
};

use super::super::{
    Ctx, Page,
    files::{FileTree, ask, path_row, refresh_button, request, trouble},
};
use crate::{
    shell::{Intent, Link},
    text,
    ui::{Dot, Keyed, element, seconds_since, set_state_dot, state_dot, text_element},
};

/// While the task runs its workspace is looked at again after this long.
const AGAIN: i64 = 60;

/// How a workspace stands: its dot and its words.
fn standing(view: &WorkspaceView, state: TaskState, now: Timestamp) -> (Dot, String) {
    let size = text::size(view.size);
    match view.kind {
        WorkspaceKind::None if state.closed() => (Dot::Done, text::WORKSPACE_GONE.get().to_owned()),
        WorkspaceKind::None => (Dot::Queued, text::WORKSPACE_NOT_YET.get().to_owned()),
        WorkspaceKind::Folder => (Dot::Done, text::WORKSPACE_OWN.get().to_owned()),
        _ if state == TaskState::Active => (Dot::Running, text::workspace_in_use(&size)),
        _ if !state.closed() => (Dot::Waiting, text::workspace_open(&size)),
        _ => match view.kept_until {
            Some(until) if until > now => {
                let left = text::duration(seconds_since(until, now));
                (Dot::Waiting, text::workspace_until(&size, &left))
            }
            Some(_) => (Dot::Waiting, text::workspace_due(&size)),
            None => (
                Dot::Card,
                text::workspace_kept(&size, view.uncommitted, view.unpushed),
            ),
        },
    }
}

/// What the look at the workspace was last sent for.
#[derive(PartialEq, Eq)]
struct Asked {
    host: String,
    state: TaskState,
}

pub struct Workspace {
    task: String,
    link: Link,
    node: NodeId,
    dot: NodeId,
    words: NodeId,
    path: NodeId,
    changed: NodeId,
    changed_name: NodeId,
    changed_list: NodeId,
    changed_rows: Keyed<NodeId>,
    files: NodeId,
    tree: Rc<RefCell<Option<FileTree>>>,
    asked: Option<Asked>,
    asked_at: Timestamp,
}

impl Workspace {
    pub fn mount(doc: &mut Document, parent: NodeId, link: &Link, task: &str) -> Self {
        let node = element(doc, parent, Tag::Section, "task-work");
        doc.set_attr(node, "id", "task-work");
        doc.set_attr(node, "hidden", true);
        let head = element(doc, node, Tag::Div, "task-work-head");
        text_element(
            doc,
            head,
            Tag::H2,
            "task-heading",
            text::WORKSPACE_NAME.get(),
        );
        let again = refresh_button(doc, head, "work-refresh");
        let line = element(doc, node, Tag::Div, "task-work-state");
        let dot = state_dot(doc, line, Dot::Queued);
        let words = element(doc, line, Tag::Span, "");
        doc.set_attr(words, "id", "work-state");
        let path = element(doc, node, Tag::Div, "task-work-path");
        let changed = element(doc, node, Tag::Div, "task-work-part");
        let changed_name = element(doc, changed, Tag::H3, "task-heading");
        let changed_list = element(doc, changed, Tag::Div, "task-work-changed");
        doc.set_attr(changed_list, "id", "work-changed");
        let files = element(doc, node, Tag::Div, "task-work-part");
        doc.set_attr(files, "id", "work-files");
        text_element(
            doc,
            files,
            Tag::H3,
            "task-heading",
            text::WORKSPACE_FILES.get(),
        );

        let tree = Rc::new(RefCell::new(None::<FileTree>));
        let (held, sender, id) = (Rc::clone(&tree), link.clone(), task.to_owned());
        doc.on(again, EventKind::Click, move |doc, _| {
            let tree = held.borrow();
            if let Some(tree) = &*tree {
                let command = ask(tree.host(), &id, Look::Workspace);
                sender.send(doc, Intent::Ask(Box::new(command)));
                tree.read(doc, &sender);
            }
        });
        Self {
            task: task.to_owned(),
            link: link.clone(),
            node,
            dot,
            words,
            path,
            changed,
            changed_name,
            changed_list,
            changed_rows: Keyed::default(),
            files,
            tree,
            asked: None,
            asked_at: Timestamp::MIN,
        }
    }

    pub fn draw(&mut self, doc: &mut Document, ctx: &Ctx, task: &TaskView) {
        // Without a machine it never ran.
        doc.set_attr(self.node, "hidden", task.host.is_none());
        let Some(host) = &task.host else { return };
        self.place(doc, host);
        self.look(doc, ctx.now, host, task.state);

        let seen = ctx
            .store
            .looks
            .get(&request(host, &self.task, Look::Workspace));
        let view = match seen {
            Some(Ok(Seen::Workspace(view))) => Some(view),
            _ => None,
        };
        let (dot, words) = match (trouble(seen), view) {
            (Some(why), _) => (Dot::Failed, why.to_owned()),
            (None, Some(view)) => standing(view, task.state, ctx.now),
            (None, None) => (Dot::Queued, text::LOADING.get().to_owned()),
        };
        set_state_dot(doc, self.dot, dot);
        doc.set_text(self.words, &words);
        let there = view.filter(|view| view.kind != WorkspaceKind::None);
        doc.set_attr(self.path, "hidden", there.is_none());
        doc.set_text(self.path, there.map_or("", |view| view.path.as_str()));
        doc.set_attr(self.files, "hidden", there.is_none());

        let changed = there.map_or(&[][..], |view| view.changed.as_slice());
        doc.set_attr(self.changed, "hidden", changed.is_empty());
        doc.set_text(self.changed_name, &text::workspace_changed(changed.len()));
        self.draw_changed(doc, host, changed);
        if there.is_some()
            && let Some(tree) = &mut *self.tree.borrow_mut()
        {
            tree.draw(doc, ctx.store);
        }
    }

    /// Has the tree of the machine the task is on.
    fn place(&self, doc: &mut Document, host: &str) {
        let mut held = self.tree.borrow_mut();
        if held.as_ref().is_some_and(|tree| tree.host() == host) {
            return;
        }
        if let Some(old) = held.take() {
            doc.remove(old.node());
        }
        let opens = opener(&self.link, host, &self.task);
        let at = (host, self.task.as_str());
        *held = Some(FileTree::mount(doc, self.files, &self.link, at, "", opens));
    }

    /// Asks the machine when the page opens and when the task starts or ends,
    /// and now and then for what changed while it runs.
    fn look(&mut self, doc: &mut Document, now: Timestamp, host: &str, state: TaskState) {
        let asked = Asked {
            host: host.to_owned(),
            state,
        };
        let moved = self.asked.as_ref() != Some(&asked);
        let due = state == TaskState::Active && seconds_since(now, self.asked_at) >= AGAIN;
        if !moved && !due {
            return;
        }
        self.asked = Some(asked);
        self.asked_at = now;
        let command = ask(host, &self.task, Look::Workspace);
        self.link.send(doc, Intent::Ask(Box::new(command)));
        if moved && let Some(tree) = &*self.tree.borrow() {
            tree.read(doc, &self.link);
        }
    }

    fn draw_changed(&mut self, doc: &mut Document, host: &str, changed: &[ChangedFile]) {
        let (link, task) = (&self.link, &self.task);
        self.changed_rows.sync(
            doc,
            self.changed_list,
            changed,
            |file| &file.path,
            |doc, file| {
                let node = doc.create(Tag::Button);
                doc.add_class(node, "file-row");
                doc.set_attr(node, "type", "button");
                doc.set_attr(node, "title", file.path.clone());
                let mark = element(doc, node, Tag::Span, "file-mark");
                path_row(doc, node, &file.path);
                let (opens, path) = (opener(link, host, task), file.path.clone());
                doc.on(node, EventKind::Click, move |doc, ev| {
                    opens(doc, &path, Some(ev));
                });
                (node, mark)
            },
            |doc, node, mark, file| {
                let (letter, word) = match file.change {
                    FileChange::Added => ("A", text::FILE_ADDED.get()),
                    FileChange::Modified => ("M", text::FILE_MODIFIED.get()),
                    FileChange::Deleted => ("D", text::FILE_DELETED.get()),
                };
                doc.set_text(*mark, letter);
                doc.set_attr(*mark, "aria-label", word);
                doc.toggle_class(*mark, "added", file.change == FileChange::Added);
                doc.toggle_class(*mark, "deleted", file.change == FileChange::Deleted);
                // There is nothing left to open.
                doc.set_attr(node, "disabled", file.change == FileChange::Deleted);
            },
        );
    }
}

/// Opens a file of the workspace; with ⌘ in a new tile.
fn opener(
    link: &Link,
    host: &str,
    task: &str,
) -> impl Fn(&mut Document, &str, Option<&Event>) + use<> {
    let (link, host, task) = (link.clone(), host.to_owned(), task.to_owned());
    move |doc, path, ev| {
        let open = Intent::Open(Page::File {
            host: host.clone(),
            task: task.clone(),
            path: path.to_owned(),
        });
        match ev {
            Some(ev) => link.go(doc, ev, open),
            None => link.send(doc, open),
        }
    }
}

#[cfg(test)]
mod tests {
    use jiff::SignedDuration;

    use super::*;

    #[test]
    fn a_closed_task_says_what_becomes_of_its_storage() {
        let now: Timestamp = "2026-12-31T04:00:00Z".parse().unwrap();
        let view = |kind, kept_until, unpushed| WorkspaceView {
            kind,
            path: "/work/T-0001/repo".to_owned(),
            size: 167 << 20,
            changed: Vec::new(),
            uncommitted: 0,
            unpushed,
            kept_until,
        };
        let say = |view: &WorkspaceView, state| standing(view, state, now);
        let gone = view(WorkspaceKind::None, None, 0);
        assert_eq!(say(&gone, TaskState::Done).0, Dot::Done);
        // The same answer before the first run is no cleaning.
        assert_eq!(say(&gone, TaskState::Inbox).0, Dot::Queued);

        let later = now + SignedDuration::from_hours(20);
        let (dot, words) = say(
            &view(WorkspaceKind::Worktree, Some(later), 0),
            TaskState::Done,
        );
        assert_eq!(dot, Dot::Waiting);
        assert!(
            words.contains("167.0 MB") && words.contains("20"),
            "{words}"
        );

        // What is nowhere else stays, and that needs the owner's eye.
        let (dot, words) = say(&view(WorkspaceKind::Clone, None, 2), TaskState::Failed);
        assert_eq!(dot, Dot::Card);
        assert!(words.contains('2'), "{words}");
        let running = view(WorkspaceKind::Clone, None, 2);
        assert_eq!(say(&running, TaskState::Active).0, Dot::Running);
    }
}
