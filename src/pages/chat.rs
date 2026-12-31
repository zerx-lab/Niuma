//! A channel as a page's content, and the team's channel on a page of its own.

use brayer::ui::{Document, NodeId, Tag};

use super::{Ctx, View, new_task_button};
use crate::{
    feed::Feed,
    shell::Link,
    state::Changes,
    text,
    ui::{element, page_header},
};

pub struct Channel(Feed);

impl Channel {
    /// The channel of the project `project`, by slug; none is the team's.
    pub fn mount(doc: &mut Document, parent: NodeId, link: &Link, project: Option<&str>) -> Self {
        let chat = element(doc, parent, Tag::Div, "chat-page");
        Self(Feed::mount(doc, chat, link, project))
    }

    /// The page of the team's channel.
    pub fn team(doc: &mut Document, bar: NodeId, view: NodeId, link: &Link) -> Self {
        let header = page_header(doc, bar, text::TEAM_CHAT.get());
        doc.add_class(header.meta, "chat-about");
        doc.set_text(header.meta, text::TEAM_CHAT_ABOUT.get());
        new_task_button(doc, header.actions, link, None);
        let body = element(doc, view, Tag::Div, "page-body");
        Self::mount(doc, body, link, None)
    }
}

impl View for Channel {
    fn update(&mut self, doc: &mut Document, ctx: &Ctx, changes: Changes) {
        self.0.update(doc, ctx, changes);
    }

    fn reveal(&mut self, doc: &mut Document, card: Option<&str>) {
        if let Some(card) = card {
            self.0.reveal(doc, card);
        }
    }
}
