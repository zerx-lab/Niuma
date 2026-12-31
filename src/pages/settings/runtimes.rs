//! The runtimes: their default order, each one's launch and options with what
//! the machines report about it, and the MCP servers every run gets.

use std::{
    cell::RefCell,
    collections::BTreeMap,
    rc::{Rc, Weak},
};

use brayer::{
    kit::{ComboHandle, DialogHandle, SegmentedAction},
    ui::{Document, EventKind, NodeId, Tag},
};
use niuma_acp::catalog::{self, How};
use niuma_core::{
    McpServer, McpTransport, ProtocolChoice, RuntimeSettings, RuntimeView, store::is_slug,
};

use super::{
    Latest,
    form::{self, Form, Item, ItemRow, Order, Row},
    general::filled,
};
use crate::{
    pages::{Ctx, View},
    shell::Link,
    state::Changes,
    text,
    ui::{Keyed, element, text_element},
};

#[derive(Clone, Default)]
struct RuntimeDraft {
    id: String,
    own: RuntimeSettings,
}

/// An MCP server as its form holds it, with both transports' fields.
#[derive(Clone, Default)]
struct McpDraft {
    name: String,
    http: bool,
    command: String,
    args: Vec<String>,
    env: BTreeMap<String, String>,
    url: String,
    headers: BTreeMap<String, String>,
}

impl From<&McpServer> for McpDraft {
    fn from(server: &McpServer) -> Self {
        let mut draft = Self {
            name: server.name.clone(),
            ..Self::default()
        };
        match &server.transport {
            McpTransport::Stdio { command, args, env } => {
                draft.command.clone_from(command);
                draft.args.clone_from(args);
                draft.env.clone_from(env);
            }
            McpTransport::Http { url, headers } => {
                draft.http = true;
                draft.url.clone_from(url);
                draft.headers.clone_from(headers);
            }
        }
        draft
    }
}

impl McpDraft {
    fn transport(&self) -> McpTransport {
        if self.http {
            McpTransport::Http {
                url: self.url.clone(),
                headers: self.headers.clone(),
            }
        } else {
            McpTransport::Stdio {
                command: self.command.clone(),
                args: self.args.clone(),
                env: self.env.clone(),
            }
        }
    }
}

/// The open dialog of a runtime.
struct RuntimeEditor {
    /// None while a runtime is added.
    id: Option<String>,
    dialog: DialogHandle,
    form: Rc<RefCell<Form<RuntimeDraft>>>,
    model: ComboHandle,
    suggested: Vec<String>,
}

/// The open dialog of an MCP server.
struct McpEditor {
    /// The server's name before this edit; none while one is added.
    name: Option<String>,
    dialog: DialogHandle,
    form: Rc<RefCell<Form<McpDraft>>>,
}

struct State {
    link: Link,
    latest: Latest,
    known: RefCell<Vec<RuntimeView>>,
    editor: RefCell<Option<RuntimeEditor>>,
    mcp: RefCell<Option<McpEditor>>,
}

pub struct Runtimes {
    state: Rc<State>,
    order: Order,
    list: NodeId,
    rows: Keyed<ItemRow>,
    /// The built-in runtimes no machine has.
    absent: NodeId,
    absent_chips: Keyed<()>,
    servers: NodeId,
    server_rows: Keyed<ItemRow>,
    no_servers: NodeId,
}

/// How the built-in runtime starts, as its command is typed: a word a line.
fn built_in_command(id: &str) -> Option<String> {
    let words: Vec<&str> = match catalog::runtime(id)?.how {
        How::Native { program, args } => std::iter::once(program)
            .chain(args.iter().copied())
            .collect(),
        How::Adapter { bin, .. } => vec![bin],
    };
    Some(words.join(" "))
}

impl State {
    fn name(&self, id: &str) -> String {
        self.latest
            .get()
            .runtimes
            .get(id)
            .and_then(|own| own.name.clone())
            .or_else(|| {
                let known = self.known.borrow();
                known.iter().find(|r| r.id == id).map(|r| r.name.clone())
            })
            .or_else(|| catalog::runtime(id).map(|r| r.name.to_owned()))
            .unwrap_or_else(|| id.to_owned())
    }

    /// Every runtime: those the machines report, then the owner's not yet
    /// reported.
    fn ids(&self) -> Vec<String> {
        let known = self.known.borrow();
        let settings = self.latest.get();
        let mut ids: Vec<String> = known.iter().map(|r| r.id.clone()).collect();
        ids.extend(
            settings
                .runtimes
                .keys()
                .filter(|id| !known.iter().any(|r| r.id == **id))
                .cloned(),
        );
        ids
    }

    /// Whether the runtime is installed, or the owner's own or changed one.
    fn listed(&self, id: &str) -> bool {
        self.latest.get().runtimes.contains_key(id)
            || (self.known.borrow().iter()).any(|r| r.id == id && (r.custom || !r.hosts.is_empty()))
    }

    fn items(&self) -> Vec<Item> {
        self.ids()
            .into_iter()
            .filter(|id| self.listed(id))
            .map(|id| {
                let name = self.name(&id);
                let known = self.known.borrow();
                let view = known.iter().find(|r| r.id == id);
                let meta = view.map_or_else(
                    || text::NO_MACHINE_HAS_IT.get().to_owned(),
                    |view| text::runtime_meta(view.protocol, view.version.as_deref(), &view.hosts),
                );
                let disabled = self
                    .latest
                    .get()
                    .runtimes
                    .get(&id)
                    .is_some_and(|own| own.disabled);
                Item {
                    id,
                    name,
                    meta,
                    disabled,
                }
            })
            .collect()
    }

    fn change(&self, doc: &mut Document, id: &str, change: impl FnOnce(&mut RuntimeSettings)) {
        self.latest.save(doc, &self.link, |s| {
            let own = s.runtimes.entry(id.to_owned()).or_default();
            change(own);
            if *own == RuntimeSettings::default() && catalog::runtime(id).is_some() {
                s.runtimes.remove(id);
            }
        });
    }

    fn open(self: &Rc<Self>, doc: &mut Document, id: Option<String>) {
        let card = form::dialog_fields(doc, "runtime-editor");
        let mut form = Form::<RuntimeDraft>::default();
        let built_in = id.as_deref().and_then(catalog::runtime);
        let custom = built_in.is_none();

        if id.is_none() {
            let weak = Rc::downgrade(self);
            form.text(
                doc,
                card,
                ("runtime-id", text::RUNTIME_ID.get(), text::SLUG_HINT.get()),
                "my-agent",
                |d| d.id.clone(),
                move |d, value| {
                    let value = value.trim();
                    if !is_slug(value) {
                        return Err(text::SLUG_INVALID.get().to_owned());
                    }
                    let taken = weak
                        .upgrade()
                        .is_some_and(|state| state.ids().iter().any(|id| id == value));
                    if value != d.id && (taken || catalog::runtime(value).is_some()) {
                        return Err(text::SLUG_TAKEN.get().to_owned());
                    }
                    value.clone_into(&mut d.id);
                    Ok(())
                },
            );
        }
        form.text(
            doc,
            card,
            ("runtime-name", text::NAME.get(), ""),
            built_in.map_or("", |r| r.name),
            |d| d.own.name.clone().unwrap_or_default(),
            |d, value| {
                d.own.name = filled(value);
                Ok(())
            },
        );
        let (command_hint, command_placeholder) = match id.as_deref().and_then(built_in_command) {
            Some(command) => (text::command_built_in(&command), String::new()),
            None => (
                text::COMMAND_HINT.get().to_owned(),
                "my-agent\nacp".to_owned(),
            ),
        };
        form.area(
            doc,
            card,
            ("runtime-command", text::COMMAND.get(), &command_hint),
            &command_placeholder,
            |d| d.own.command.as_deref().unwrap_or_default().join("\n"),
            move |d, value| {
                let words = form::lines(value);
                if custom && words.is_empty() {
                    return Err(text::COMMAND_MISSING.get().to_owned());
                }
                d.own.command = (!words.is_empty()).then_some(words);
                Ok(())
            },
        );
        form.area(
            doc,
            card,
            ("runtime-env", text::ENV.get(), text::ENV_HINT.get()),
            "API_KEY=${MY_API_KEY}",
            |d| form::join_pairs(&d.own.env),
            |d, value| {
                d.own.env = form::pairs(value)?;
                Ok(())
            },
        );
        let model = form.combo(
            doc,
            card,
            ("runtime-model", text::MODEL.get(), ""),
            built_in
                .map(|r| r.model_hint)
                .filter(|hint| !hint.is_empty())
                .unwrap_or(text::MODEL_DEFAULT.get()),
            |d| d.own.model.clone().unwrap_or_default(),
            |d, value| {
                d.own.model = filled(value);
                Ok(())
            },
        );
        form.area(
            doc,
            card,
            (
                "runtime-options",
                text::OPTIONS.get(),
                text::OPTIONS_HINT.get(),
            ),
            "reasoning_effort=high",
            |d| form::join_pairs(&d.own.options),
            |d, value| {
                d.own.options = form::pairs(value)?;
                Ok(())
            },
        );
        let negotiated = id.as_deref().and_then(|id| {
            let known = self.known.borrow();
            known.iter().find(|r| r.id == id).and_then(|r| r.protocol)
        });
        form.segmented(
            doc,
            card,
            (
                "runtime-protocol",
                text::PROTOCOL.get(),
                &text::negotiated(negotiated),
            ),
            &[
                ("auto", text::PROTOCOL_AUTO.get()),
                ("v1", "v1"),
                ("v2", "v2"),
            ],
            |d| {
                match d.own.protocol {
                    ProtocolChoice::Auto => "auto",
                    ProtocolChoice::V1 => "v1",
                    ProtocolChoice::V2 => "v2",
                }
                .to_owned()
            },
            |d, value| {
                d.own.protocol = match value {
                    "v1" => ProtocolChoice::V1,
                    "v2" => ProtocolChoice::V2,
                    _ => ProtocolChoice::Auto,
                };
                Ok(())
            },
        );

        let name = id.as_deref().map(|id| self.name(id));
        let delete = id.clone().filter(|_| custom).map(|id| {
            let weak = Rc::downgrade(self);
            let name = self.name(&id);
            Box::new(move |doc: &mut Document| {
                let (weak, id) = (weak.clone(), id.clone());
                form::confirm(
                    doc,
                    &text::delete_title(&name),
                    text::RUNTIME_DELETE_BODY.get(),
                    text::DELETE_RUNTIME.get(),
                    move |doc| {
                        if let Some(state) = weak.upgrade() {
                            state.delete(doc, &id);
                        }
                    },
                );
            }) as form::Action
        });
        let state = Rc::clone(self);
        let Some(dialog) = form::edit_dialog(
            doc,
            "runtime",
            (name.as_deref(), text::RUNTIME_NEW.get()),
            card,
            move |doc| state.save(doc),
            delete,
        ) else {
            return;
        };
        *self.editor.borrow_mut() = Some(RuntimeEditor {
            id,
            dialog,
            form: Rc::new(RefCell::new(form)),
            model,
            suggested: Vec::new(),
        });
        self.fill(doc);
    }

    fn draft(&self, id: &str) -> RuntimeDraft {
        RuntimeDraft {
            id: id.to_owned(),
            own: self
                .latest
                .get()
                .runtimes
                .get(id)
                .cloned()
                .unwrap_or_default(),
        }
    }

    fn fill(&self, doc: &mut Document) {
        form::drop_closed(doc, &self.editor, |editor| editor.dialog);
        let mut held = self.editor.borrow_mut();
        let Some(editor) = held.as_mut() else {
            return;
        };
        let Some(id) = &editor.id else {
            editor
                .form
                .borrow_mut()
                .merge(doc, &RuntimeDraft::default());
            return;
        };
        editor.form.borrow_mut().merge(doc, &self.draft(id));
        let known = self.known.borrow();
        let view = known.iter().find(|r| r.id == *id);
        let models: Vec<String> = view
            .map(|r| r.models.iter().map(|(id, _)| id.clone()).collect())
            .unwrap_or_default();
        if editor.suggested != models {
            editor.model.set_suggestions(doc, models.clone());
            editor.suggested = models;
        }
    }

    /// Sends what the runtime's dialog holds; false keeps it open.
    fn save(&self, doc: &mut Document) -> bool {
        let Some((id, form)) = self
            .editor
            .borrow()
            .as_ref()
            .map(|editor| (editor.id.clone(), Rc::clone(&editor.form)))
        else {
            return true;
        };
        let base = id.as_deref().map(|id| self.draft(id)).unwrap_or_default();
        let Some(next) = form.borrow_mut().submit(doc, &base) else {
            return false;
        };
        self.change(doc, &next.id, |own| {
            // The switch is not part of the form.
            let disabled = own.disabled;
            *own = next.own;
            own.disabled = disabled;
        });
        *self.editor.borrow_mut() = None;
        true
    }

    /// Removes the owner's runtime from the settings and the orders there.
    fn delete(&self, doc: &mut Document, id: &str) {
        if let Some(editor) = self.editor.borrow_mut().take() {
            editor.dialog.close(doc);
        }
        self.latest.save(doc, &self.link, |s| {
            s.runtimes.remove(id);
            s.runtime_order.retain(|held| held != id);
            for member in s.members.values_mut() {
                member.runtimes.retain(|held| held != id);
            }
        });
    }

    fn delete_server(&self, doc: &mut Document, name: &str) {
        if let Some(editor) = self.mcp.borrow_mut().take() {
            editor.dialog.close(doc);
        }
        self.latest.save(doc, &self.link, |s| {
            s.mcp_servers.retain(|server| server.name != name);
        });
    }

    fn server(&self, name: &str) -> McpDraft {
        self.latest
            .get()
            .mcp_servers
            .iter()
            .find(|server| server.name == name)
            .map(McpDraft::from)
            .unwrap_or_default()
    }

    fn open_server(self: &Rc<Self>, doc: &mut Document, name: Option<String>) {
        let card = form::dialog_fields(doc, "mcp-editor");
        let mut form = Form::<McpDraft>::default();
        let weak = Rc::downgrade(self);
        form.text(
            doc,
            card,
            ("mcp-name", text::NAME.get(), ""),
            "docs",
            |d| d.name.clone(),
            move |d, value| {
                let value = value.trim();
                if value.is_empty() {
                    return Err(text::NAME_MISSING.get().to_owned());
                }
                let taken = weak.upgrade().is_some_and(|state| {
                    let servers = &state.latest.get().mcp_servers;
                    servers.iter().any(|server| server.name == value)
                });
                if taken && d.name != value {
                    return Err(text::NAME_TAKEN.get().to_owned());
                }
                value.clone_into(&mut d.name);
                Ok(())
            },
        );
        let kind = form.segmented(
            doc,
            card,
            ("mcp-kind", text::MCP_KIND.get(), ""),
            &[("stdio", text::MCP_STDIO.get()), ("http", "HTTP")],
            |d| if d.http { "http" } else { "stdio" }.to_owned(),
            |d, value| {
                d.http = value == "http";
                Ok(())
            },
        );
        form.text(
            doc,
            card,
            ("mcp-command", text::COMMAND.get(), ""),
            "npx",
            |d| d.command.clone(),
            |d, value| {
                if !d.http && value.trim().is_empty() {
                    return Err(text::COMMAND_MISSING.get().to_owned());
                }
                value.trim().clone_into(&mut d.command);
                Ok(())
            },
        );
        form.area(
            doc,
            card,
            ("mcp-args", text::ARGS.get(), text::ARGS_HINT.get()),
            "",
            |d| d.args.join("\n"),
            |d, value| {
                d.args = form::lines(value);
                Ok(())
            },
        );
        form.area(
            doc,
            card,
            ("mcp-env", text::ENV.get(), text::ENV_HINT.get()),
            "",
            |d| form::join_pairs(&d.env),
            |d, value| {
                d.env = form::pairs(value)?;
                Ok(())
            },
        );
        form.text(
            doc,
            card,
            ("mcp-url", text::URL.get(), ""),
            "https://example.com/mcp",
            |d| d.url.clone(),
            |d, value| {
                let url = value.trim();
                if d.http && !(url.starts_with("https://") || url.starts_with("http://")) {
                    return Err(text::URL_INVALID.get().to_owned());
                }
                url.clone_into(&mut d.url);
                Ok(())
            },
        );
        form.area(
            doc,
            card,
            ("mcp-headers", text::HEADERS.get(), text::HEADERS_HINT.get()),
            "Authorization=Bearer ${DOCS_TOKEN}",
            |d| form::join_pairs(&d.headers),
            |d, value| {
                d.headers = form::pairs(value)?;
                Ok(())
            },
        );

        let form = Rc::new(RefCell::new(form));
        let weak_form = Rc::downgrade(&form);
        doc.on_action::<SegmentedAction>(kind.root, move |doc, action| {
            let SegmentedAction::Select(value) = action;
            if let Some(form) = weak_form.upgrade() {
                show_transport(doc, &form.borrow(), value == "http");
            }
            true
        });
        let draft = name.as_deref().map(|name| self.server(name));
        let draft = draft.unwrap_or_default();
        form.borrow_mut().merge(doc, &draft);
        show_transport(doc, &form.borrow(), draft.http);

        let delete = name.clone().map(|name| {
            let weak = Rc::downgrade(self);
            Box::new(move |doc: &mut Document| {
                let (weak, name) = (weak.clone(), name.clone());
                form::confirm(
                    doc,
                    &text::delete_title(&name),
                    text::MCP_DELETE_BODY.get(),
                    text::DELETE_MCP.get(),
                    move |doc| {
                        if let Some(state) = weak.upgrade() {
                            state.delete_server(doc, &name);
                        }
                    },
                );
            }) as form::Action
        });
        let state = Rc::clone(self);
        let Some(dialog) = form::edit_dialog(
            doc,
            "mcp",
            (name.as_deref(), text::MCP_NEW.get()),
            card,
            move |doc| state.save_server(doc),
            delete,
        ) else {
            return;
        };
        *self.mcp.borrow_mut() = Some(McpEditor { name, dialog, form });
    }

    /// Sends what the server's dialog holds; false keeps it open.
    fn save_server(&self, doc: &mut Document) -> bool {
        let Some((name, form)) = self
            .mcp
            .borrow()
            .as_ref()
            .map(|editor| (editor.name.clone(), Rc::clone(&editor.form)))
        else {
            return true;
        };
        let base = name
            .as_deref()
            .map(|name| self.server(name))
            .unwrap_or_default();
        let Some(next) = form.borrow_mut().submit(doc, &base) else {
            return false;
        };
        self.latest.save(doc, &self.link, |s| {
            let held = name
                .as_deref()
                .and_then(|name| s.mcp_servers.iter_mut().find(|server| server.name == name));
            match held {
                Some(server) => {
                    server.name.clone_from(&next.name);
                    server.transport = next.transport();
                }
                None => s.mcp_servers.push(McpServer {
                    name: next.name.clone(),
                    disabled: false,
                    transport: next.transport(),
                }),
            }
        });
        *self.mcp.borrow_mut() = None;
        true
    }
}

/// Shows the fields of the chosen transport.
fn show_transport(doc: &mut Document, form: &Form<McpDraft>, http: bool) {
    let shown = |doc: &mut Document, row: Option<Row>, on: bool| {
        if let Some(row) = row {
            form::show(doc, row.root, on);
        }
    };
    for id in ["mcp-command", "mcp-args", "mcp-env"] {
        shown(doc, form.row(id), !http);
    }
    for id in ["mcp-url", "mcp-headers"] {
        shown(doc, form.row(id), http);
    }
}

impl Runtimes {
    pub fn mount(doc: &mut Document, parent: NodeId, link: &Link, latest: Latest) -> Self {
        let order_card = form::group(
            doc,
            parent,
            text::DEFAULT_ORDER.get(),
            text::DEFAULT_ORDER_HINT.get(),
        );
        let order = {
            let (latest, link) = (latest.clone(), link.clone());
            Order::new(
                doc,
                order_card,
                "runtime-order",
                text::ORDER_EMPTY.get(),
                move |doc, ids| {
                    latest.save(doc, &link, |s| s.runtime_order = ids.to_vec());
                },
            )
        };

        let card = form::group(
            doc,
            parent,
            text::SECTION_RUNTIMES.get(),
            text::SECTION_RUNTIMES_HINT.get(),
        );
        let list = element(doc, card, Tag::Div, "frm-list");
        let absent = element(doc, card, Tag::Div, "frm-absent");
        doc.set_attr(absent, "id", "runtimes-absent");
        text_element(doc, absent, Tag::P, "frm-hint", text::RUNTIMES_ABSENT.get());
        let absent_chips = element(doc, absent, Tag::Div, "frm-chips");
        let add = element(doc, card, Tag::Div, "frm-bar");

        let mcp_card = form::group(doc, parent, text::MCP.get(), text::MCP_HINT.get());
        let servers = element(doc, mcp_card, Tag::Div, "frm-list");
        let no_servers = form::note(doc, mcp_card, text::MCP_EMPTY.get());
        let mcp_add = element(doc, mcp_card, Tag::Div, "frm-bar");

        let state = Rc::new(State {
            link: link.clone(),
            latest,
            known: RefCell::default(),
            editor: RefCell::default(),
            mcp: RefCell::default(),
        });
        let weak = Rc::downgrade(&state);
        form::button(
            doc,
            add,
            "runtime-add",
            text::RUNTIME_ADD.get(),
            move |doc| {
                if let Some(state) = weak.upgrade() {
                    state.open(doc, None);
                }
            },
        );
        let weak = Rc::downgrade(&state);
        form::button(doc, mcp_add, "mcp-add", text::MCP_ADD.get(), move |doc| {
            if let Some(state) = weak.upgrade() {
                state.open_server(doc, None);
            }
        });
        Self {
            state,
            order,
            list,
            rows: Keyed::default(),
            absent: absent_chips,
            absent_chips: Keyed::default(),
            servers,
            server_rows: Keyed::default(),
            no_servers,
        }
    }

    fn paint(&mut self, doc: &mut Document) {
        let items = self.state.items();
        let weak: Weak<State> = Rc::downgrade(&self.state);
        self.rows.sync(
            doc,
            self.list,
            &items,
            |item| &item.id,
            |doc, item| {
                let (enable, edit) = (weak.clone(), weak.clone());
                let (on_id, edit_id) = (item.id.clone(), item.id.clone());
                form::item_row(
                    doc,
                    "runtime",
                    item,
                    move |doc, on| {
                        if let Some(state) = enable.upgrade() {
                            state.change(doc, &on_id, |own| own.disabled = !on);
                        }
                    },
                    move |doc| {
                        if let Some(state) = edit.upgrade() {
                            state.open(doc, Some(edit_id.clone()));
                        }
                    },
                )
            },
            |doc, _, row, item| form::update_row(doc, row, item),
        );

        let absent: Vec<(String, String)> = self
            .state
            .ids()
            .into_iter()
            .filter(|id| !self.state.listed(id))
            .map(|id| {
                let name = self.state.name(&id);
                (id, name)
            })
            .collect();
        if let Some(block) = doc.parent(self.absent) {
            form::show(doc, block, !absent.is_empty());
        }
        self.absent_chips.sync(
            doc,
            self.absent,
            &absent,
            |(id, _)| id,
            |doc, (id, name)| {
                let chip = doc.create(Tag::Button);
                doc.add_class(chip, "frm-chip");
                doc.set_attr(chip, "type", "button");
                doc.set_attr(chip, "id", format!("runtime-absent-{id}"));
                doc.append_text(chip, name);
                let (weak, id) = (weak.clone(), id.clone());
                doc.on(chip, EventKind::Click, move |doc, _| {
                    if let Some(state) = weak.upgrade() {
                        state.open(doc, Some(id.clone()));
                    }
                });
                (chip, ())
            },
            |_, _, (), _| {},
        );

        let servers: Vec<Item> = self
            .state
            .latest
            .get()
            .mcp_servers
            .iter()
            .map(|server| Item {
                id: server.name.clone(),
                name: server.name.clone(),
                meta: match &server.transport {
                    McpTransport::Stdio { command, args, .. } => {
                        format!("{command} {}", args.join(" "))
                    }
                    McpTransport::Http { url, .. } => url.clone(),
                },
                disabled: server.disabled,
            })
            .collect();
        form::show(doc, self.no_servers, servers.is_empty());
        self.server_rows.sync(
            doc,
            self.servers,
            &servers,
            |item| &item.id,
            |doc, item| {
                let (enable, edit) = (weak.clone(), weak.clone());
                let (on_name, edit_name) = (item.id.clone(), item.id.clone());
                form::item_row(
                    doc,
                    "mcp",
                    item,
                    move |doc, on| {
                        if let Some(state) = enable.upgrade() {
                            state.latest.save(doc, &state.link, |s| {
                                for server in &mut s.mcp_servers {
                                    if server.name == on_name {
                                        server.disabled = !on;
                                    }
                                }
                            });
                        }
                    },
                    move |doc| {
                        if let Some(state) = edit.upgrade() {
                            state.open_server(doc, Some(edit_name.clone()));
                        }
                    },
                )
            },
            |doc, _, row, item| form::update_row(doc, row, item),
        );
    }
}

impl View for Runtimes {
    fn update(&mut self, doc: &mut Document, ctx: &Ctx, changes: Changes) {
        if !changes.any(Changes::SETTINGS | Changes::STATUS) {
            return;
        }
        if changes.any(Changes::STATUS) {
            self.state
                .known
                .borrow_mut()
                .clone_from(&ctx.store.status.runtimes);
        }
        let order = self.state.latest.get().runtime_order.clone();
        let items: Vec<(String, String)> = self
            .state
            .ids()
            .into_iter()
            .filter(|id| self.state.listed(id) || order.contains(id))
            .map(|id| {
                let name = self.state.name(&id);
                (id, name)
            })
            .collect();
        self.order.items(doc, items);
        if changes.any(Changes::SETTINGS) && self.order.chosen() != order {
            form::Control::set(&self.order, doc, &order.join("\n"));
        }
        self.paint(doc);
        self.state.fill(doc);
        if changes.any(Changes::SETTINGS) {
            form::drop_closed(doc, &self.state.mcp, |editor| editor.dialog);
            let mcp = self
                .state
                .mcp
                .borrow()
                .as_ref()
                .map(|editor| (editor.name.clone(), Rc::clone(&editor.form)));
            if let Some((Some(name), form)) = mcp {
                let draft = self.state.server(&name);
                form.borrow_mut().merge(doc, &draft);
            }
        }
    }
}
