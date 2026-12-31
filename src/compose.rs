//! The box a message is written in, after Tern's composer: the words on top,
//! under them a row for what belongs to the message, and the round send button
//! at its end.

use brayer::{
    icons::Icon,
    kit::{Composer, IconButton, TextAreaHandle},
    ui::{Document, EventKind, NodeId, Tag},
};

use crate::ui::element;

#[derive(Clone, Copy)]
pub struct ComposeBox {
    pub root: NodeId,
    /// The mounted [`Composer`], which emits what is typed and submitted.
    pub field: NodeId,
    pub area: TextAreaHandle,
    /// The row under the words, up to the send button.
    pub lead: NodeId,
    pub send: NodeId,
}

impl ComposeBox {
    pub fn mount(doc: &mut Document, parent: NodeId, composer: Composer, send: &str) -> Self {
        let root = element(doc, parent, Tag::Div, "compose");
        let field = doc.mount_component::<Composer>(root, composer);
        let area = doc
            .component_state::<Composer>(field)
            .expect("the composer was just mounted")
            .area();
        let bar = element(doc, root, Tag::Div, "compose-bar");
        let lead = element(doc, bar, Tag::Div, "compose-lead");
        let send = doc.mount_component::<IconButton>(
            bar,
            IconButton::default()
                .icon(Icon::ArrowUp)
                .label(send)
                .title(send),
        );
        doc.add_class(send, "compose-send");
        // The whole box takes the click a person means for the field.
        doc.on(root, EventKind::Click, move |doc, ev| {
            if [root, bar, lead].contains(&ev.target) {
                area.focus(doc);
            }
        });
        Self {
            root,
            field,
            area,
            lead,
            send,
        }
    }

    /// Whether there is something the button would send.
    pub fn set_sendable(&self, doc: &mut Document, on: bool) {
        doc.set_attr(self.send, "disabled", !on);
        doc.toggle_class(self.send, "dis", !on);
    }
}
