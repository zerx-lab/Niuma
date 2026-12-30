//! Signing in: the hub's address when it is unknown, the owner's email, then
//! the code that came by mail or that `niumad login` prints on the primary.

use std::{cell::Cell, rc::Rc};

use brayer::{
    kit::{Button, FieldAction, FieldHandle, TextField},
    ui::{Document, EventKind, NodeId, Tag, ui},
};

use super::{Ctx, View};
use crate::{
    hub::normalize_url,
    shell::{Intent, Link},
    state::{Changes, Command, LoginDelivery},
    text,
    ui::{element, page_header, text_element},
};

/// Between two codes by mail.
const RESEND_MS: f64 = 60_000.0;
/// The characters of a login code.
const CODE_LENGTH: usize = 8;

/// The call whose answer is awaited.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Send,
    Verify,
}

/// A field and the line that says what is wrong with it.
#[derive(Clone, Copy)]
struct Field {
    field: FieldHandle,
    error: NodeId,
}

impl Field {
    fn mount(
        doc: &mut Document,
        parent: NodeId,
        id: &str,
        label: &str,
        hint: &str,
    ) -> (NodeId, Self) {
        // Not `ui!(retain …)`: a second field in the same parent would patch
        // the first one's row.
        let row = element(doc, parent, Tag::Div, "login-row");
        text_element(doc, row, Tag::Span, "login-label", label);
        let slot = element(doc, row, Tag::Div, "login-input");
        let error = element(doc, row, Tag::P, "login-error");
        doc.set_attr(error, "id", format!("{id}-error"));
        doc.set_attr(error, "role", "alert");
        doc.set_attr(error, "hidden", true);
        let node = doc.mount_component::<TextField>(
            slot,
            TextField::<()>::default().label(label).placeholder(hint),
        );
        let field = doc
            .component_state::<TextField>(node)
            .expect("the field was just mounted")
            .field();
        doc.patch_attr(field.input, "id", id);
        (node, Self { field, error })
    }

    fn value(self, doc: &Document) -> String {
        self.field.value(doc).trim().to_owned()
    }

    fn say(self, doc: &mut Document, error: Option<&str>) {
        self.field.set_invalid(doc, error.is_some());
        line(doc, self.error, error);
    }
}

/// Shows `words` in a line, or hides it.
fn line(doc: &mut Document, node: NodeId, words: Option<&str>) {
    doc.set_text(node, words.unwrap_or_default());
    doc.set_attr(node, "hidden", words.is_none());
}

struct Form {
    link: Link,
    /// The line with the known address.
    hub_line: NodeId,
    hub_url: NodeId,
    hub_row: NodeId,
    hub: Field,
    email: Field,
    send_row: NodeId,
    send: NodeId,
    /// What shows once a code is on its way.
    code_part: NodeId,
    note: NodeId,
    code: Field,
    submit: NodeId,
    resend_row: NodeId,
    resend: NodeId,
    countdown: NodeId,
    error: NodeId,
    pending: Cell<Option<Step>>,
    /// The address is being changed by hand.
    changing_hub: Cell<bool>,
    /// Which countdown runs, and when it ends.
    round: Cell<u32>,
    resend_at: Cell<f64>,
}

fn send_button(busy: bool) -> Button {
    Button::default()
        .label(if busy {
            text::LOGIN_SENDING.get()
        } else {
            text::LOGIN_SEND.get()
        })
        .accent(true)
        .busy(busy)
}

fn submit_button(busy: bool) -> Button {
    Button::default()
        .label(if busy {
            text::LOGIN_SUBMITTING.get()
        } else {
            text::LOGIN_SUBMIT.get()
        })
        .accent(true)
        .busy(busy)
}

fn resend_button() -> Button {
    Button::default()
        .label(text::LOGIN_RESEND.get())
        .quiet(true)
        .sm(true)
}

impl Form {
    /// Asks for a code, after checking what was typed.
    fn send(&self, doc: &mut Document) {
        if self.pending.get().is_some() {
            return;
        }
        line(doc, self.error, None);
        let asks_hub = doc.attr(self.hub_row, "hidden").is_none();
        let hub = self.hub.value(doc);
        let hub_problem = if !asks_hub {
            None
        } else if hub.is_empty() {
            Some(text::LOGIN_NO_HUB.get())
        } else if hub.contains(char::is_whitespace)
            || !(hub.contains('.') || hub.contains("localhost"))
        {
            Some(text::LOGIN_BAD_HUB.get())
        } else {
            None
        };
        let email = self.email.value(doc);
        let email_problem = if email.is_empty() {
            Some(text::LOGIN_NO_EMAIL.get())
        } else if !email.contains('@') {
            Some(text::LOGIN_BAD_EMAIL.get())
        } else {
            None
        };
        self.hub.say(doc, hub_problem);
        self.email.say(doc, email_problem);
        if hub_problem.is_some() {
            self.hub.field.focus(doc);
            return;
        }
        if email_problem.is_some() {
            self.email.field.focus(doc);
            return;
        }
        self.pending.set(Some(Step::Send));
        doc.patch_component::<Button>(self.send, send_button(true));
        if asks_hub {
            self.changing_hub.set(false);
            let url = normalize_url(&hub);
            self.ask(doc, Command::UseHub { url });
        }
        self.ask(doc, Command::StartLogin { email });
    }

    fn verify(&self, doc: &mut Document) {
        if self.pending.get().is_some() {
            return;
        }
        line(doc, self.error, None);
        // A code is often pasted with spaces or a dash in it.
        let code: String = self
            .code
            .value(doc)
            .chars()
            .filter(|c| !c.is_whitespace() && *c != '-')
            .map(|c| c.to_ascii_uppercase())
            .collect();
        if code.len() != CODE_LENGTH || !code.bytes().all(|c| c.is_ascii_alphanumeric()) {
            self.code.say(doc, Some(text::LOGIN_BAD_CODE.get()));
            self.code.field.focus(doc);
            return;
        }
        self.code.say(doc, None);
        self.pending.set(Some(Step::Verify));
        doc.patch_component::<Button>(self.submit, submit_button(true));
        let email = self.email.value(doc);
        self.ask(doc, Command::VerifyLogin { email, code });
    }

    fn ask(&self, doc: &mut Document, command: Command) {
        self.link.send(doc, Intent::Ask(Box::new(command)));
    }

    /// The answer is here: the buttons take clicks again.
    fn settled(&self, doc: &mut Document) -> Option<Step> {
        let step = self.pending.take();
        match step {
            Some(Step::Send) => {
                doc.patch_component::<Button>(self.send, send_button(false));
            }
            Some(Step::Verify) => {
                doc.patch_component::<Button>(self.submit, submit_button(false));
            }
            None => {}
        }
        step
    }

    fn change_hub(&self, doc: &mut Document) {
        self.changing_hub.set(true);
        self.settled(doc);
        // A code of the old hub is no use at the new one.
        self.round.set(self.round.get() + 1);
        doc.set_attr(self.code_part, "hidden", true);
        doc.set_attr(self.send_row, "hidden", false);
        doc.set_attr(self.hub_line, "hidden", true);
        doc.set_attr(self.hub_row, "hidden", false);
        self.hub.field.focus(doc);
    }
}

/// Writes how long the next code by mail is away, once a second.
fn count_down(doc: &mut Document, form: Rc<Form>, round: u32) {
    if form.round.get() != round {
        return;
    }
    let left = ((form.resend_at.get() - doc.now) / 1000.0).ceil();
    let waiting = left > 0.0;
    // Offered only once it can be used.
    doc.set_attr(form.resend, "hidden", waiting);
    let words = waiting.then(|| text::login_resend_in(left as u32));
    line(doc, form.countdown, words.as_deref());
    if waiting {
        let owner = form.countdown;
        doc.after_for(owner, 1000.0, move |doc| count_down(doc, form, round));
    }
}

pub struct Login {
    form: Rc<Form>,
    /// Whether the first field has been given the focus.
    focused: bool,
}

impl Login {
    pub fn mount(doc: &mut Document, bar: NodeId, view: NodeId, link: &Link) -> Self {
        page_header(doc, bar, text::LOGIN.get());
        let (mut root, mut hub_line, mut hub_url, mut change_slot) = (
            NodeId::default(),
            NodeId::default(),
            NodeId::default(),
            NodeId::default(),
        );
        ui!(retain doc, view =>
            <div id="login" class="login" ref={&mut root}>
                <h2 class="login-title">{text::LOGIN_TITLE.get()}</h2>
                <div class="login-hub" hidden ref={&mut hub_line}>
                    <span id="login-hub-url" class="login-hub-url" ref={&mut hub_url}/>
                    <span ref={&mut change_slot}/>
                </div>
            </div>
        );
        let (hub_node, hub) = Field::mount(
            doc,
            root,
            "login-hub",
            text::LOGIN_HUB.get(),
            text::LOGIN_HUB_HINT.get(),
        );
        let hub_row = doc
            .parent(doc.parent(hub_node).expect("in its slot"))
            .expect("in its row");
        let (email_node, email) = Field::mount(
            doc,
            root,
            "login-email",
            text::LOGIN_EMAIL.get(),
            text::LOGIN_EMAIL_HINT.get(),
        );
        let (mut send_row, mut code_part, mut note) =
            (NodeId::default(), NodeId::default(), NodeId::default());
        ui!(retain doc, root => <div class="login-actions" ref={&mut send_row}/>);
        ui!(retain doc, root =>
            <div class="login-code" hidden ref={&mut code_part}>
                <p id="login-note" class="login-note" role="status" ref={&mut note}/>
            </div>
        );
        let (code_node, code) = Field::mount(
            doc,
            code_part,
            "login-code",
            text::LOGIN_CODE.get(),
            text::LOGIN_CODE_HINT.get(),
        );
        let (mut submit_row, mut resend_row, mut countdown, mut error) = (
            NodeId::default(),
            NodeId::default(),
            NodeId::default(),
            NodeId::default(),
        );
        ui!(retain doc, code_part => <div class="login-actions" ref={&mut submit_row}/>);
        ui!(retain doc, code_part =>
            <div class="login-resend" ref={&mut resend_row}>
                <span id="login-countdown" class="login-countdown" hidden ref={&mut countdown}/>
            </div>
        );
        ui!(retain doc, root =>
            <p id="login-error" class="login-error" role="alert" hidden ref={&mut error}/>
        );

        let change = doc.mount_component::<Button>(
            change_slot,
            Button::default()
                .label(text::LOGIN_CHANGE_HUB.get())
                .quiet(true)
                .sm(true),
        );
        doc.set_attr(change, "id", "login-change-hub");
        let send = doc.mount_component::<Button>(send_row, send_button(false));
        doc.set_attr(send, "id", "login-send");
        let submit = doc.mount_component::<Button>(submit_row, submit_button(false));
        doc.set_attr(submit, "id", "login-submit");
        let resend = doc.mount_component::<Button>(resend_row, resend_button());
        doc.set_attr(resend, "id", "login-resend");

        let form = Rc::new(Form {
            link: link.clone(),
            hub_line,
            hub_url,
            hub_row,
            hub,
            email,
            send_row,
            send,
            code_part,
            note,
            code,
            submit,
            resend_row,
            resend,
            countdown,
            error,
            pending: Cell::new(None),
            changing_hub: Cell::new(false),
            round: Cell::new(0),
            resend_at: Cell::new(0.0),
        });

        for (node, field, step) in [
            (hub_node, hub, Step::Send),
            (email_node, email, Step::Send),
            (code_node, code, Step::Verify),
        ] {
            let form = Rc::clone(&form);
            doc.on_action::<FieldAction>(node, move |doc, action| {
                match action {
                    FieldAction::Input(_) => field.say(doc, None),
                    FieldAction::Submit(_) if step == Step::Send => form.send(doc),
                    FieldAction::Submit(_) => form.verify(doc),
                    FieldAction::Escape => {}
                }
                true
            });
        }
        let on = |doc: &mut Document, node: NodeId, act: fn(&Form, &mut Document)| {
            let form = Rc::clone(&form);
            doc.on(node, EventKind::Click, move |doc, _| act(&form, doc));
        };
        on(doc, send, Form::send);
        on(doc, submit, Form::verify);
        on(doc, resend, Form::send);
        on(doc, change, Form::change_hub);

        Self {
            form,
            focused: false,
        }
    }
}

impl View for Login {
    fn update(&mut self, doc: &mut Document, ctx: &Ctx, changes: Changes) {
        let form = &self.form;
        let known = ctx.store.hub.as_deref();
        let asks_hub = known.is_none() || form.changing_hub.get();
        doc.set_attr(form.hub_row, "hidden", !asks_hub);
        doc.set_attr(form.hub_line, "hidden", asks_hub);
        if let Some(url) = known {
            doc.set_text(form.hub_url, &text::login_hub(url));
            if !form.changing_hub.get() {
                form.hub.field.set_value(doc, url);
            }
        }

        if let Some(failure) = &ctx.store.failure {
            match form.settled(doc) {
                Some(Step::Send) => form.email.say(doc, Some(failure)),
                Some(Step::Verify) => form.code.say(doc, Some(failure)),
                None => line(doc, form.error, Some(failure)),
            }
        } else if changes.any(Changes::ACCOUNT)
            && form.pending.get() == Some(Step::Send)
            && let Some(delivery) = ctx.store.login
        {
            form.settled(doc);
            let by_mail = delivery == LoginDelivery::Email;
            doc.set_text(
                form.note,
                if by_mail {
                    text::LOGIN_SENT_EMAIL.get()
                } else {
                    text::LOGIN_SENT_CLI.get()
                },
            );
            doc.set_attr(form.code_part, "hidden", false);
            doc.set_attr(form.send_row, "hidden", true);
            // A code from `niumad login` is not sent again from here.
            doc.set_attr(form.resend_row, "hidden", !by_mail);
            form.round.set(form.round.get() + 1);
            if by_mail {
                form.resend_at.set(doc.now + RESEND_MS);
                count_down(doc, Rc::clone(form), form.round.get());
            }
            form.code.field.focus(doc);
        }

        if !self.focused {
            self.focused = true;
            let first = if asks_hub { form.hub } else { form.email };
            first.field.focus(doc);
        }
    }
}
