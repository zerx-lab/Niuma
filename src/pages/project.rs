//! A project: its channel, board or list, with the switch between them, its
//! settings and a new task in the header.

use brayer::{
    icons::Icon,
    kit::IconButton,
    ui::{Document, EventKind, NodeId, Tag},
};

use super::{Ctx, Mode, Page, View, content, new_task_button, view_switch};
use crate::{
    shell::{Intent, Link},
    state::Changes,
    text,
    ui::{Header, Shown, StateView, element, page_header, project_dot, set_project_color},
};

pub struct ProjectPage {
    slug: String,
    dot: NodeId,
    header: Header,
    switch: NodeId,
    absent: NodeId,
    state: StateView,
    body: NodeId,
    content: Box<dyn View>,
}

impl ProjectPage {
    pub fn mount(
        doc: &mut Document,
        bar: NodeId,
        view: NodeId,
        link: &Link,
        slug: &str,
        mode: Mode,
    ) -> Self {
        let dot = project_dot(doc, bar, None);
        let header = page_header(doc, bar, slug);
        let held = slug.to_owned();
        let switch = view_switch(
            doc,
            bar,
            header.actions,
            link,
            text::VIEW_CHAT.get(),
            mode,
            move |mode| Page::Project(held.clone(), mode),
        );
        let settings = doc.mount_component::<IconButton>(
            header.actions,
            IconButton::default()
                .icon(Icon::Gear)
                .label(text::PROJECT_SETTINGS.get())
                .title(text::PROJECT_SETTINGS.get()),
        );
        doc.set_attr(settings, "id", "project-settings");
        let (handle_link, page) = (link.clone(), Page::ProjectSettings(slug.to_owned()));
        doc.on(settings, EventKind::Click, move |doc, _| {
            handle_link.send(doc, Intent::Open(page.clone()));
        });
        new_task_button(doc, header.actions, link, Some(slug.to_owned()));

        let absent = element(doc, view, Tag::Div, "project-absent");
        let state = StateView::mount(doc, absent);
        let (body, content) = content(doc, view, link, Some(slug), mode);
        Self {
            slug: slug.to_owned(),
            dot,
            header,
            switch,
            absent,
            state,
            body,
            content,
        }
    }
}

impl View for ProjectPage {
    fn reveal(&mut self, doc: &mut Document, card: Option<&str>) {
        self.content.reveal(doc, card);
    }

    fn update(&mut self, doc: &mut Document, ctx: &Ctx, changes: Changes) {
        let store = ctx.store;
        let loaded = store.loaded(Changes::PROJECTS);
        let project = store.project(&self.slug).filter(|p| !p.archived);
        set_project_color(doc, self.dot, project.map(|p| p.color));
        let gone = loaded && project.is_none();
        doc.set_attr(self.header.actions, "hidden", gone);
        doc.set_attr(self.switch, "hidden", gone);
        doc.set_attr(self.body, "hidden", project.is_none());
        doc.set_attr(self.absent, "hidden", project.is_some());
        let Some(project) = project else {
            doc.set_text(self.header.meta, "");
            self.state.show(
                doc,
                if gone {
                    Shown::Message {
                        icon: Icon::Folder,
                        title: text::PROJECT_GONE.get().to_owned(),
                        body: text::PROJECT_GONE_HINT.get().to_owned(),
                    }
                } else {
                    Shown::Loading
                },
            );
            return;
        };
        doc.set_text(self.header.title, &project.name);
        doc.set_text(self.header.meta, &project.goal);
        self.content.update(doc, ctx, changes);
    }
}
