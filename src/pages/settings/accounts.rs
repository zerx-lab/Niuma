//! The AI accounts runs sign in with, what each machine says about them, and
//! the secrets their environments name.

use std::{
    cell::RefCell,
    collections::BTreeMap,
    rc::{Rc, Weak},
};

use brayer::{
    icons::Icon,
    kit::{Button, Dialog, DialogHandle, FieldHandle, SelectAction},
    ui::{Document, EventKind, NodeId, Tag},
};
use jiff::{Timestamp, tz::TimeZone};
use niuma_acp::catalog::{self, How};
use niuma_core::{Account, HostView, RuntimeView, schedule, store::is_slug};

use super::{
    Latest,
    form::{self, Control as _, Dropdown, Form, Item, ItemRow},
    general::filled,
};
use crate::{
    pages::{Ctx, View, hosts::account_state},
    shell::{Intent, Link},
    state::{Changes, Command},
    text,
    ui::{Keyed, element, text_element},
};

/// An account as its form holds it.
#[derive(Clone, Default)]
struct Draft {
    id: String,
    runtime: String,
    label: String,
    priority: i32,
    env: BTreeMap<String, String>,
}

impl From<&Account> for Draft {
    fn from(account: &Account) -> Self {
        Self {
            id: account.id.clone(),
            runtime: account.runtime.clone(),
            label: account.label.clone(),
            priority: account.priority,
            env: account.env.clone(),
        }
    }
}

/// The open dialog.
struct Editor {
    /// None while an account is added.
    id: Option<String>,
    dialog: DialogHandle,
    form: Rc<RefCell<Form<Draft>>>,
    runtime: Dropdown,
}

struct State {
    link: Link,
    latest: Latest,
    runtimes: RefCell<Vec<RuntimeView>>,
    editor: RefCell<Option<Editor>>,
}

pub struct Accounts {
    state: Rc<State>,
    list: NodeId,
    empty: NodeId,
    rows: Keyed<ItemRow>,
    secret_list: NodeId,
    no_secrets: NodeId,
    secrets: Keyed<()>,
}

/// What the owner types on a machine to sign the account `id` of `runtime` in,
/// for a runtime that keeps one folder per account.
fn login_command(runtime: &str, id: &str) -> Option<String> {
    let runtime = catalog::runtime(runtime)?;
    let variable = runtime.account_env?;
    let words = catalog::login_command(runtime).map_or_else(
        // Signing in is part of the CLI's own interface.
        || match runtime.how {
            How::Native { program, .. } => program.to_owned(),
            How::Adapter { cli, .. } => cli.to_owned(),
        },
        |words| words.join(" "),
    );
    Some(format!("{variable}=~/.niuma/accounts/{id} {words}"))
}

/// Shows how to sign the account `id` of `runtime` in, or hides `row` when the
/// runtime has no command for it.
fn show_login(doc: &mut Document, row: form::Row, runtime: &str, id: &str) {
    for child in doc.children(row.control).to_vec() {
        doc.remove(child);
    }
    let command = login_command(runtime, id);
    form::show(doc, row.root, command.is_some());
    if let Some(command) = command {
        form::command_line(doc, row.control, "account-login", &command);
    }
}

/// The step after adding an account: signing it in.
fn login_dialog(doc: &mut Document, runtime: &str, id: &str) {
    let Some(app) = doc.get_element_by_id("app") else {
        return;
    };
    let Some(command) = login_command(runtime, id) else {
        return;
    };
    let fields = form::dialog_fields(doc, "account-login-step");
    form::note(doc, fields, text::ACCOUNT_LOGIN_HINT.get());
    form::command_line(doc, fields, "account-login", &command);
    Dialog::new(text::account_login_title(id))
        .cancel(text::CLOSE.get())
        .body(move |doc, body| doc.append(body, fields))
        .open(doc, app);
}

/// What each machine says about the account.
fn states(account: &Account, hosts: &[HostView], now: Timestamp, zone: &TimeZone) -> Vec<String> {
    hosts
        .iter()
        .filter_map(|host| {
            let held = host
                .accounts
                .iter()
                .find(|held| held.id == account.id && held.runtime == account.runtime)?;
            Some(text::on_host(&host.name, &account_state(held, now, zone)))
        })
        .collect()
}

impl State {
    fn runtime_name(&self, id: &str) -> String {
        self.runtimes
            .borrow()
            .iter()
            .find(|held| held.id == id)
            .map(|held| held.name.clone())
            .or_else(|| catalog::runtime(id).map(|held| held.name.to_owned()))
            .unwrap_or_else(|| id.to_owned())
    }

    fn runtime_options(&self) -> Vec<(String, String)> {
        crate::agent::offered(&self.runtimes.borrow(), &[])
    }

    fn account(&self, id: &str) -> Option<Draft> {
        self.latest
            .get()
            .accounts
            .iter()
            .find(|account| account.id == id)
            .map(Draft::from)
    }

    /// What the form starts from: the account held, or a new one of the first
    /// runtime.
    fn draft(&self, id: Option<&str>) -> Draft {
        id.and_then(|id| self.account(id)).unwrap_or_else(|| Draft {
            runtime: crate::agent::installed(&self.runtimes.borrow())
                .next()
                .unwrap_or_default()
                .to_owned(),
            ..Draft::default()
        })
    }

    fn open(self: &Rc<Self>, doc: &mut Document, id: Option<String>) {
        let card = form::dialog_fields(doc, "account-editor");
        let mut form = Form::<Draft>::default();

        if id.is_none() {
            let weak = Rc::downgrade(self);
            form.text(
                doc,
                card,
                ("account-id", text::ACCOUNT_ID.get(), text::SLUG_HINT.get()),
                "claude-work",
                |d| d.id.clone(),
                move |d, value| {
                    let value = value.trim();
                    if !is_slug(value) {
                        return Err(text::SLUG_INVALID.get().to_owned());
                    }
                    let taken = weak
                        .upgrade()
                        .is_some_and(|state| state.account(value).is_some());
                    if value != d.id && taken {
                        return Err(text::SLUG_TAKEN.get().to_owned());
                    }
                    value.clone_into(&mut d.id);
                    Ok(())
                },
            );
        }
        let runtime = form.select(
            doc,
            card,
            ("account-runtime", "Runtime", ""),
            |d| d.runtime.clone(),
            |d, value| {
                if value.is_empty() {
                    return Err(text::RUNTIME_MISSING.get().to_owned());
                }
                value.clone_into(&mut d.runtime);
                Ok(())
            },
        );
        form::set_options(doc, runtime, &self.runtime_options());
        form.text(
            doc,
            card,
            ("account-label", text::ACCOUNT_LABEL.get(), ""),
            text::ACCOUNT_LABEL_HINT.get(),
            |d| d.label.clone(),
            |d, value| {
                d.label = filled(value).unwrap_or_default();
                Ok(())
            },
        );
        form.text(
            doc,
            card,
            (
                "account-priority",
                text::PRIORITY.get(),
                text::ACCOUNT_PRIORITY_HINT.get(),
            ),
            "0",
            |d| d.priority.to_string(),
            |d, value| {
                d.priority = form::whole(value, -1000)?;
                Ok(())
            },
        );
        form.area(
            doc,
            card,
            ("account-env", text::ENV.get(), text::ENV_HINT.get()),
            "ANTHROPIC_API_KEY=${ANTHROPIC_KEY}",
            |d| form::join_pairs(&d.env),
            |d, value| {
                d.env = form::pairs(value)?;
                Ok(())
            },
        );

        form.merge(doc, &self.draft(id.as_deref()));
        // A new account has its command in a step of its own.
        if let Some(id) = id.clone() {
            let row = form::row(
                doc,
                card,
                "account-login",
                text::ACCOUNT_LOGIN.get(),
                text::ACCOUNT_LOGIN_HINT.get(),
            );
            show_login(doc, row, &runtime.value(doc), &id);
            doc.on_action::<SelectAction>(runtime.0, move |doc, action| {
                let SelectAction::Change(runtime) = action;
                show_login(doc, row, runtime, &id);
                true
            });
        }

        let delete = id.clone().map(|id| {
            let weak = Rc::downgrade(self);
            Box::new(move |doc: &mut Document| {
                let (weak, id) = (weak.clone(), id.clone());
                form::confirm(
                    doc,
                    &text::delete_title(&id),
                    text::ACCOUNT_DELETE_BODY.get(),
                    text::DELETE_ACCOUNT.get(),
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
            "account",
            (id.as_deref(), text::ACCOUNT_NEW.get()),
            card,
            move |doc| state.save(doc),
            delete,
        ) else {
            return;
        };
        *self.editor.borrow_mut() = Some(Editor {
            id,
            dialog,
            form: Rc::new(RefCell::new(form)),
            runtime,
        });
    }

    fn delete(&self, doc: &mut Document, id: &str) {
        if let Some(editor) = self.editor.borrow_mut().take() {
            editor.dialog.close(doc);
        }
        self.latest.save(doc, &self.link, |s| {
            s.accounts.retain(|account| account.id != id);
        });
    }

    /// Sends what the dialog holds; false keeps it open.
    fn save(&self, doc: &mut Document) -> bool {
        let Some((id, form)) = self
            .editor
            .borrow()
            .as_ref()
            .map(|editor| (editor.id.clone(), Rc::clone(&editor.form)))
        else {
            return true;
        };
        let base = self.draft(id.as_deref());
        let Some(next) = form.borrow_mut().submit(doc, &base) else {
            return false;
        };
        let added = id
            .is_none()
            .then(|| (next.runtime.clone(), next.id.clone()));
        self.latest.save(doc, &self.link, |s| {
            match s.accounts.iter_mut().find(|account| account.id == next.id) {
                Some(account) => {
                    account.runtime = next.runtime;
                    account.label = next.label;
                    account.priority = next.priority;
                    account.env = next.env;
                }
                None => s.accounts.push(Account {
                    id: next.id,
                    runtime: next.runtime,
                    label: next.label,
                    priority: next.priority,
                    disabled: false,
                    env: next.env,
                }),
            }
        });
        *self.editor.borrow_mut() = None;
        if let Some((runtime, id)) = added {
            login_dialog(doc, &runtime, &id);
        }
        true
    }
}

impl Accounts {
    pub fn mount(doc: &mut Document, parent: NodeId, link: &Link, latest: Latest) -> Self {
        let card = form::group(
            doc,
            parent,
            text::SECTION_ACCOUNTS.get(),
            text::SECTION_ACCOUNTS_HINT.get(),
        );
        let list = element(doc, card, Tag::Div, "frm-list");
        let empty = form::note(doc, card, text::ACCOUNT_EMPTY.get());
        let bar = element(doc, card, Tag::Div, "frm-bar");

        let state = Rc::new(State {
            link: link.clone(),
            latest,
            runtimes: RefCell::default(),
            editor: RefCell::default(),
        });
        let weak = Rc::downgrade(&state);
        form::button(
            doc,
            bar,
            "account-add",
            text::ACCOUNT_ADD.get(),
            move |doc| {
                if let Some(state) = weak.upgrade() {
                    state.open(doc, None);
                }
            },
        );

        let secrets = form::group(doc, parent, text::SECRETS.get(), text::SECRETS_HINT.get());
        let secret_list = element(doc, secrets, Tag::Div, "frm-list");
        let no_secrets = form::note(doc, secrets, text::SECRET_EMPTY.get());
        mount_secret_form(doc, secrets, link);

        Self {
            state,
            list,
            empty,
            rows: Keyed::default(),
            secret_list,
            no_secrets,
            secrets: Keyed::default(),
        }
    }

    fn paint_accounts(&mut self, doc: &mut Document, ctx: &Ctx) {
        let settings = self.state.latest.get().clone();
        let zone = schedule::zone(&settings.owner.timezone);
        let items: Vec<Item> = settings
            .accounts
            .iter()
            .map(|account| {
                let mut meta = vec![
                    self.state.runtime_name(&account.runtime),
                    text::priority_of(account.priority),
                ];
                meta.extend(states(account, &ctx.store.status.hosts, ctx.now, &zone));
                Item {
                    id: account.id.clone(),
                    name: if account.label.is_empty() {
                        account.id.clone()
                    } else {
                        account.label.clone()
                    },
                    meta: meta.join(" · "),
                    disabled: account.disabled,
                }
            })
            .collect();
        form::show(doc, self.empty, items.is_empty());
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
                    "account",
                    item,
                    move |doc, on| {
                        if let Some(state) = enable.upgrade() {
                            state.latest.save(doc, &state.link, |s| {
                                for account in &mut s.accounts {
                                    if account.id == on_id {
                                        account.disabled = !on;
                                    }
                                }
                            });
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
    }

    fn paint_secrets(&mut self, doc: &mut Document, ctx: &Ctx) {
        let names = &ctx.store.secrets;
        form::show(doc, self.no_secrets, names.is_empty());
        let link = self.state.link.clone();
        self.secrets.sync(
            doc,
            self.secret_list,
            names,
            |name| name,
            |doc, name| {
                let row = doc.create(Tag::Div);
                doc.add_class(row, "frm-line");
                doc.set_attr(row, "id", format!("secret-{name}"));
                let words = element(doc, row, Tag::Div, "frm-words");
                let title = text_element(doc, words, Tag::Span, "frm-item-name", name);
                doc.add_class(title, "frm-mono");
                let (link, name) = (link.clone(), name.clone());
                form::button(
                    doc,
                    row,
                    &format!("secret-delete-{name}"),
                    text::DELETE.get(),
                    move |doc| {
                        let (link, held) = (link.clone(), name.clone());
                        form::confirm(
                            doc,
                            &text::delete_title(&held),
                            text::SECRET_DELETE_BODY.get(),
                            text::DELETE_SECRET.get(),
                            move |doc| set_secret(doc, &link, held.clone(), None),
                        );
                    },
                );
                (row, ())
            },
            |_, _, (), _| {},
        );
    }
}

fn set_secret(doc: &mut Document, link: &Link, name: String, value: Option<String>) {
    link.send(
        doc,
        Intent::Ask(Box::new(Command::SetSecret { name, value })),
    );
}

/// Whether `name` can stand in `${name}`.
fn is_variable(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// The two fields that write a secret. A value is never read back, so there is
/// nothing to merge.
fn mount_secret_form(doc: &mut Document, parent: NodeId, link: &Link) {
    let name_row = form::row(doc, parent, "secret-name", text::SECRET_NAME.get(), "");
    let name: FieldHandle = form::text_field(
        doc,
        name_row.control,
        "secret-name",
        text::SECRET_NAME.get(),
        "ANTHROPIC_KEY",
    );
    let value_row = form::row(doc, parent, "secret-value", text::SECRET_VALUE.get(), "");
    let value = form::text_field(
        doc,
        value_row.control,
        "secret-value",
        text::SECRET_VALUE.get(),
        "",
    );
    doc.set_attr(value.input, "type", "password");
    let foot = element(doc, parent, Tag::Div, "frm-foot");
    let save = doc.mount_component::<Button>(
        foot,
        Button::default()
            .label(text::SECRET_SAVE.get())
            .icon(Some(Icon::Lock)),
    );
    doc.set_attr(save, "id", "secret-save");
    let link = link.clone();
    doc.on(save, EventKind::Click, move |doc, _| {
        let held = name.value(doc).trim().to_owned();
        let secret = value.value(doc);
        let bad_name = (!is_variable(&held)).then_some(text::SECRET_NAME_INVALID.get());
        let no_value = secret
            .is_empty()
            .then_some(text::SECRET_VALUE_MISSING.get());
        name_row.error(doc, bad_name);
        value_row.error(doc, no_value);
        if bad_name.is_none() && no_value.is_none() {
            set_secret(doc, &link, held, Some(secret));
            name.set_value(doc, "");
            value.set_value(doc, "");
        }
    });
}

impl View for Accounts {
    fn update(&mut self, doc: &mut Document, ctx: &Ctx, changes: Changes) {
        if changes.any(Changes::ACCOUNT) {
            self.paint_secrets(doc, ctx);
        }
        if !changes.any(Changes::SETTINGS | Changes::STATUS | Changes::CLOCK) {
            return;
        }
        if changes.any(Changes::STATUS) {
            self.state
                .runtimes
                .borrow_mut()
                .clone_from(&ctx.store.status.runtimes);
        }
        self.paint_accounts(doc, ctx);
        if !changes.any(Changes::SETTINGS | Changes::STATUS) {
            return;
        }
        form::drop_closed(doc, &self.state.editor, |editor| editor.dialog);
        let open = self
            .state
            .editor
            .borrow()
            .as_ref()
            .map(|editor| (editor.id.clone(), Rc::clone(&editor.form), editor.runtime));
        if let Some((id, form, runtime)) = open {
            if changes.any(Changes::STATUS) {
                form::set_options(doc, runtime, &self.state.runtime_options());
            }
            if let Some(id) = id {
                let draft = self.state.draft(Some(&id));
                form.borrow_mut().merge(doc, &draft);
            }
        }
    }
}
