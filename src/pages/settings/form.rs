//! The one shape of the forms in settings, project settings and machines:
//! labelled rows with a hint and an error, saved as a whole by one button.
//! What arrives while a form is open is merged into it: a field nobody typed in
//! follows, a typed one stays and says it was changed elsewhere.

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
};

use brayer::{
    icons::Icon,
    kit::{
        Button, CheckAction, Checkbox, CheckboxHandle, Combo, ComboHandle, Dialog, DialogHandle,
        DialogSize, FieldHandle, IconButton, Segmented, SegmentedHandle, Select, SelectOption,
        Side, Switch, SwitchAction, SwitchHandle, TextArea, TextAreaHandle, TextField, toast,
    },
    ui::{Document, EventKind, Key, NodeId, ScrollBlock, Tag},
};

use crate::{
    pages::automation::open_form,
    text,
    ui::{Keyed, element, text_element},
};

/// What a field holds, read and written as text.
pub trait Control {
    fn value(&self, doc: &Document) -> String;
    fn set(&self, doc: &mut Document, value: &str);
}

impl Control for FieldHandle {
    fn value(&self, doc: &Document) -> String {
        FieldHandle::value(*self, doc)
    }

    fn set(&self, doc: &mut Document, value: &str) {
        self.set_value(doc, value);
    }
}

impl Control for TextAreaHandle {
    fn value(&self, doc: &Document) -> String {
        TextAreaHandle::value(*self, doc)
    }

    fn set(&self, doc: &mut Document, value: &str) {
        self.set_value(doc, value);
    }
}

impl Control for ComboHandle {
    fn value(&self, doc: &Document) -> String {
        ComboHandle::value(*self, doc)
    }

    fn set(&self, doc: &mut Document, value: &str) {
        self.set_value(doc, value);
    }
}

impl Control for SegmentedHandle {
    fn value(&self, doc: &Document) -> String {
        SegmentedHandle::value(*self, doc).unwrap_or_default()
    }

    fn set(&self, doc: &mut Document, value: &str) {
        self.set_value(doc, value);
    }
}

/// A `Select` by its root.
#[derive(Clone, Copy)]
pub struct Dropdown(pub NodeId);

impl Control for Dropdown {
    fn value(&self, doc: &Document) -> String {
        Select::current(doc, self.0).unwrap_or_default()
    }

    fn set(&self, doc: &mut Document, value: &str) {
        Select::set_value(doc, self.0, Some(value.to_owned()));
    }
}

/// Replaces the choices of a dropdown and keeps what it shows.
pub fn set_options(doc: &mut Document, dropdown: Dropdown, options: &[(String, String)]) {
    let chosen = dropdown.value(doc);
    let mut list: Vec<SelectOption<String>> = options
        .iter()
        .map(|(id, label)| SelectOption::new(id.clone(), label.clone()))
        .collect();
    // A value nobody offers is still shown, so saving does not change it.
    if !options.iter().any(|(id, _)| *id == chosen) {
        list.push(SelectOption::new(chosen.clone(), chosen.clone()));
    }
    Select::set_options(doc, dropdown.0, list);
    dropdown.set(doc, &chosen);
}

/// Writes `message` into `node`, which is hidden without one.
pub fn say(doc: &mut Document, node: NodeId, message: Option<&str>) {
    doc.set_text(node, message.unwrap_or_default());
    if message.is_some() {
        doc.remove_attr(node, "hidden");
    } else {
        doc.set_attr(node, "hidden", true);
    }
}

/// Shows or hides `node`.
pub fn show(doc: &mut Document, node: NodeId, shown: bool) {
    if shown {
        doc.remove_attr(node, "hidden");
    } else {
        doc.set_attr(node, "hidden", true);
    }
}

/// A titled block of rows; returns the surface the rows go into.
pub fn group(doc: &mut Document, parent: NodeId, title: &str, hint: &str) -> NodeId {
    let section = element(doc, parent, Tag::Section, "frm-group");
    if !title.is_empty() {
        text_element(doc, section, Tag::H2, "frm-title", title);
    }
    if !hint.is_empty() {
        text_element(doc, section, Tag::P, "frm-about", hint);
    }
    element(doc, section, Tag::Div, "frm-card")
}

/// A line of explanation inside a group.
pub fn note(doc: &mut Document, parent: NodeId, words: &str) -> NodeId {
    text_element(doc, parent, Tag::P, "frm-text", words)
}

/// One labelled row. Its error is `#<id>-error`, its note `#<id>-note`.
#[derive(Clone, Copy)]
pub struct Row {
    pub root: NodeId,
    /// Where the control goes.
    pub control: NodeId,
    error: NodeId,
    note: NodeId,
}

impl Row {
    pub fn error(self, doc: &mut Document, message: Option<&str>) {
        say(doc, self.error, message);
        doc.toggle_class(self.root, "invalid", message.is_some());
    }

    fn note(self, doc: &mut Document, message: Option<&str>) {
        say(doc, self.note, message);
    }
}

pub fn row(doc: &mut Document, parent: NodeId, id: &str, label: &str, hint: &str) -> Row {
    let root = element(doc, parent, Tag::Div, "frm-row");
    doc.set_attr(root, "id", format!("{id}-row"));
    if !label.is_empty() {
        text_element(doc, root, Tag::Span, "frm-label", label);
    }
    let body = element(doc, root, Tag::Div, "frm-body");
    let control = element(doc, body, Tag::Div, "frm-control");
    let line = |doc: &mut Document, class: &str, suffix: &str| {
        let node = element(doc, body, Tag::P, class);
        doc.set_attr(node, "id", format!("{id}-{suffix}"));
        doc.set_attr(node, "hidden", true);
        node
    };
    let error = line(doc, "frm-error", "error");
    doc.set_attr(error, "role", "alert");
    let note = line(doc, "frm-note", "note");
    if !hint.is_empty() {
        text_element(doc, body, Tag::P, "frm-hint", hint);
    }
    let row = Row {
        root,
        control,
        error,
        note,
    };
    doc.on(root, EventKind::Input, move |doc, _| row.error(doc, None));
    row
}

/// A row's control with what was last heard about its value.
struct Field {
    row: Row,
    control: Box<dyn Control>,
    /// The last value that came from outside; none before the first.
    heard: Option<String>,
    /// What the control showed for it; anything else was typed here.
    base: String,
    /// What was last saved from here, so its echo is not taken for a change
    /// elsewhere.
    sent: Option<String>,
}

impl Field {
    fn merge(&mut self, doc: &mut Document, incoming: String) {
        if self.heard.as_ref() == Some(&incoming) {
            return;
        }
        let typed = self.control.value(doc);
        if self.sent.take().as_ref() == Some(&incoming) {
            self.base.clone_from(&incoming);
            self.row.note(doc, None);
        } else if typed == self.base {
            self.control.set(doc, &incoming);
            self.base = self.control.value(doc);
            self.row.note(doc, None);
        } else {
            let differs = typed != incoming;
            self.row
                .note(doc, differs.then_some(text::CHANGED_ELSEWHERE.get()));
            self.base.clone_from(&incoming);
        }
        self.heard = Some(incoming);
    }

    /// Writes the value as it is saved back into the control.
    fn commit(&mut self, doc: &mut Document, value: String) {
        if self.control.value(doc) != value {
            self.control.set(doc, &value);
        }
        self.row.note(doc, None);
        self.sent = Some(value);
    }
}

type Get<T> = Box<dyn Fn(&T) -> String>;
type Put<T> = Box<dyn Fn(&mut T, &str) -> Result<(), String>>;

struct Binding<T> {
    id: String,
    field: Field,
    get: Get<T>,
    put: Put<T>,
}

/// The save button and what it says.
struct Footer {
    status: NodeId,
    /// Saved and not yet heard back.
    pending: bool,
}

/// The fields of one form over a `T`: each reads its value from a `T` and
/// writes it back into one.
pub struct Form<T> {
    bindings: Vec<Binding<T>>,
    footer: Option<Footer>,
}

/// A row's id, label and hint.
pub type Label<'a> = (&'a str, &'a str, &'a str);

impl<T: Clone> Default for Form<T> {
    fn default() -> Self {
        Self {
            bindings: Vec::new(),
            footer: None,
        }
    }
}

impl<T: Clone> Form<T> {
    fn bind(
        &mut self,
        row: Row,
        id: &str,
        control: impl Control + 'static,
        base: String,
        get: impl Fn(&T) -> String + 'static,
        put: impl Fn(&mut T, &str) -> Result<(), String> + 'static,
    ) {
        self.bindings.push(Binding {
            id: id.to_owned(),
            field: Field {
                row,
                control: Box::new(control),
                heard: None,
                base,
                sent: None,
            },
            get: Box::new(get),
            put: Box::new(put),
        });
    }

    /// A row with a control the caller builds in it.
    pub fn custom<C: Control + Clone + 'static>(
        &mut self,
        doc: &mut Document,
        parent: NodeId,
        (id, label, hint): Label,
        build: impl FnOnce(&mut Document, NodeId) -> C,
        get: impl Fn(&T) -> String + 'static,
        put: impl Fn(&mut T, &str) -> Result<(), String> + 'static,
    ) -> C {
        let row = row(doc, parent, id, label, hint);
        let control = build(doc, row.control);
        let base = control.value(doc);
        self.bind(row, id, control.clone(), base, get, put);
        control
    }

    pub fn text(
        &mut self,
        doc: &mut Document,
        parent: NodeId,
        (id, label, hint): Label,
        placeholder: &str,
        get: impl Fn(&T) -> String + 'static,
        put: impl Fn(&mut T, &str) -> Result<(), String> + 'static,
    ) -> FieldHandle {
        let build = |doc: &mut Document, slot| text_field(doc, slot, id, label, placeholder);
        self.custom(doc, parent, (id, label, hint), build, get, put)
    }

    pub fn area(
        &mut self,
        doc: &mut Document,
        parent: NodeId,
        (id, label, hint): Label,
        placeholder: &str,
        get: impl Fn(&T) -> String + 'static,
        put: impl Fn(&mut T, &str) -> Result<(), String> + 'static,
    ) -> TextAreaHandle {
        let build = |doc: &mut Document, slot| text_area(doc, slot, id, label, placeholder);
        self.custom(doc, parent, (id, label, hint), build, get, put)
    }

    /// One of a few choices, each `(value, label)`.
    pub fn segmented(
        &mut self,
        doc: &mut Document,
        parent: NodeId,
        (id, label, hint): Label,
        options: &[(&str, &str)],
        get: impl Fn(&T) -> String + 'static,
        put: impl Fn(&mut T, &str) -> Result<(), String> + 'static,
    ) -> SegmentedHandle {
        let build = |doc: &mut Document, slot| {
            let options = options
                .iter()
                .map(|&(value, label)| (value.to_owned(), label.to_owned()))
                .collect();
            let root = doc.mount_component::<Segmented>(
                slot,
                Segmented::default().class("mode-seg").options(options),
            );
            doc.set_attr(root, "id", id.to_owned());
            doc.set_attr(root, "aria-label", label.to_owned());
            // The component's first child is its thumb.
            let thumb = doc.children(root)[0];
            SegmentedHandle { root, thumb }
        };
        self.custom(doc, parent, (id, label, hint), build, get, put)
    }

    /// A dropdown; its choices are set with [`set_options`].
    pub fn select(
        &mut self,
        doc: &mut Document,
        parent: NodeId,
        (id, label, hint): Label,
        get: impl Fn(&T) -> String + 'static,
        put: impl Fn(&mut T, &str) -> Result<(), String> + 'static,
    ) -> Dropdown {
        let build = |doc: &mut Document, slot| {
            let root = doc.mount_component::<Select>(slot, Select::default().label(label));
            doc.set_attr(root, "id", id.to_owned());
            Dropdown(root)
        };
        self.custom(doc, parent, (id, label, hint), build, get, put)
    }

    /// A field to type in, with values to pick from.
    pub fn combo(
        &mut self,
        doc: &mut Document,
        parent: NodeId,
        (id, label, hint): Label,
        placeholder: &str,
        get: impl Fn(&T) -> String + 'static,
        put: impl Fn(&mut T, &str) -> Result<(), String> + 'static,
    ) -> ComboHandle {
        let build = |doc: &mut Document, slot| {
            let combo = Combo::default()
                .label(label)
                .placeholder(placeholder)
                .mount_in(doc, slot);
            doc.set_attr(combo.field().input, "id", id.to_owned());
            combo
        };
        self.custom(doc, parent, (id, label, hint), build, get, put)
    }

    /// The row of the field `id`, to show or hide it.
    pub fn row(&self, id: &str) -> Option<Row> {
        self.bindings
            .iter()
            .find(|binding| binding.id == id)
            .map(|binding| binding.field.row)
    }

    /// The accent button that saves the form, and what it says.
    pub fn footer(&mut self, doc: &mut Document, parent: NodeId, id: &str, label: &str) -> NodeId {
        let bar = element(doc, parent, Tag::Div, "frm-foot");
        let status = element(doc, bar, Tag::Span, "frm-status");
        doc.set_attr(status, "id", format!("{id}-status"));
        doc.set_attr(status, "role", "status");
        doc.set_attr(status, "hidden", true);
        let button =
            doc.mount_component::<Button>(bar, Button::default().label(label).accent(true));
        doc.set_attr(button, "id", id.to_owned());
        self.footer = Some(Footer {
            status,
            pending: false,
        });
        button
    }

    pub fn status(&mut self, doc: &mut Document, message: Option<&str>) {
        if let Some(footer) = &mut self.footer {
            footer.pending = false;
            say(doc, footer.status, message);
        }
    }

    /// Takes what is now saved elsewhere.
    pub fn merge(&mut self, doc: &mut Document, value: &T) {
        for binding in &mut self.bindings {
            binding.field.merge(doc, (binding.get)(value));
        }
    }

    /// Says `已保存` once what was saved has come back.
    pub fn confirm_saved(&mut self, doc: &mut Document) {
        if let Some(footer) = &mut self.footer
            && std::mem::take(&mut footer.pending)
        {
            say(doc, footer.status, Some(text::SAVED.get()));
        }
    }

    /// `base` with the fields written into it, or each wrong field's error.
    pub fn submit(&mut self, doc: &mut Document, base: &T) -> Option<T> {
        let mut next = base.clone();
        let mut wrong = None;
        for binding in &self.bindings {
            let value = binding.field.control.value(doc);
            match (binding.put)(&mut next, &value) {
                Ok(()) => binding.field.row.error(doc, None),
                Err(message) => {
                    binding.field.row.error(doc, Some(&message));
                    wrong.get_or_insert(binding.field.row.root);
                }
            }
        }
        if let Some(row) = wrong {
            // The first wrong field may be scrolled away, in a dialog above all.
            doc.after_layout(row, move |doc| {
                doc.scroll_into_view(row, ScrollBlock::Nearest);
            });
            self.status(doc, Some(text::FORM_INVALID.get()));
            return None;
        }
        for binding in &mut self.bindings {
            let saved = (binding.get)(&next);
            binding.field.commit(doc, saved);
        }
        if let Some(footer) = &mut self.footer {
            footer.pending = true;
            say(doc, footer.status, None);
        }
        Some(next)
    }
}

/// A one-line field whose input has the id `id`.
pub fn text_field(
    doc: &mut Document,
    parent: NodeId,
    id: &str,
    label: &str,
    placeholder: &str,
) -> FieldHandle {
    let root = doc.mount_component::<TextField>(
        parent,
        TextField::<()>::default()
            .label(label)
            .placeholder(placeholder),
    );
    let handle = doc
        .component_state::<TextField>(root)
        .expect("a mounted text field")
        .field();
    doc.set_attr(handle.input, "id", id.to_owned());
    handle
}

/// A field of several lines whose textarea has the id `id`.
pub fn text_area(
    doc: &mut Document,
    parent: NodeId,
    id: &str,
    label: &str,
    placeholder: &str,
) -> TextAreaHandle {
    let root = doc.mount_component::<TextArea>(
        parent,
        TextArea::<()>::default()
            .label(label)
            .placeholder(placeholder)
            .min_rows(2)
            .max_rows(12),
    );
    let handle = doc
        .component_state::<TextArea>(root)
        .expect("a mounted textarea")
        .area();
    doc.set_attr(handle.input, "id", id.to_owned());
    handle
}

/// A switch that saves at once.
pub fn switch(
    doc: &mut Document,
    parent: NodeId,
    id: &str,
    label: &str,
    hint: &str,
    changed: impl Fn(&mut Document, bool) + 'static,
) -> SwitchHandle {
    let slot = element(doc, parent, Tag::Div, "frm-switch");
    let words = element(doc, slot, Tag::Div, "frm-words");
    text_element(doc, words, Tag::Span, "frm-item-name", label);
    if !hint.is_empty() {
        text_element(doc, words, Tag::Span, "frm-item-meta", hint);
    }
    toggle(doc, slot, id, label, changed)
}

/// The switch of a list's item, which saves at once; `name` says what it
/// turns on.
pub fn toggle(
    doc: &mut Document,
    parent: NodeId,
    id: &str,
    name: &str,
    changed: impl Fn(&mut Document, bool) + 'static,
) -> SwitchHandle {
    let switch = Switch::<()>::default().aria_label(name).render(doc, parent);
    doc.set_attr(switch.root, "id", id.to_owned());
    doc.on_action::<SwitchAction>(switch.root, move |doc, &SwitchAction::Changed(on)| {
        changed(doc, on);
        true
    });
    switch
}

/// A box of a saved form.
pub fn checkbox(doc: &mut Document, parent: NodeId, id: &str, label: &str) -> CheckboxHandle {
    let root = doc.mount_component::<Checkbox>(parent, Checkbox::<()>::default().label(label));
    doc.set_attr(root, "id", id.to_owned());
    CheckboxHandle { root }
}

/// Runs `changed` when the box is ticked or cleared.
pub fn on_check(
    doc: &mut Document,
    handle: CheckboxHandle,
    changed: impl Fn(&mut Document) + 'static,
) {
    doc.on_action::<CheckAction>(handle.root, move |doc, _| {
        changed(doc);
        true
    });
}

/// A version with what is to be said about it, and buttons after it.
pub struct VersionRow {
    pub words: NodeId,
    pub actions: NodeId,
}

impl VersionRow {
    /// Removes the buttons.
    pub fn clear(&self, doc: &mut Document) {
        for child in doc.children(self.actions).to_vec() {
            doc.remove(child);
        }
    }
}

pub fn version_row(doc: &mut Document, parent: NodeId, id: &str, label: &str) -> VersionRow {
    let row = element(doc, parent, Tag::Div, "frm-row");
    doc.add_class(row, "frm-version");
    text_element(doc, row, Tag::Span, "frm-label", label);
    let words = element(doc, row, Tag::Span, "frm-version-words");
    doc.set_attr(words, "id", id.to_owned());
    let actions = element(doc, row, Tag::Div, "frm-version-actions");
    VersionRow { words, actions }
}

/// A quiet button that runs `run`.
pub fn button(
    doc: &mut Document,
    parent: NodeId,
    id: &str,
    label: &str,
    run: impl Fn(&mut Document) + 'static,
) -> NodeId {
    let node = doc.mount_component::<Button>(parent, Button::default().label(label).sm(true));
    doc.set_attr(node, "id", id.to_owned());
    doc.on(node, EventKind::Click, move |doc, _| run(doc));
    node
}

pub fn icon_button(
    doc: &mut Document,
    parent: NodeId,
    id: &str,
    icon: Icon,
    label: &str,
    run: impl Fn(&mut Document) + 'static,
) -> NodeId {
    let node = doc.mount_component::<IconButton>(
        parent,
        IconButton::default().icon(icon).label(label).title(label),
    );
    doc.set_attr(node, "id", id.to_owned());
    doc.on(node, EventKind::Click, move |doc, _| run(doc));
    node
}

/// A command to run in a terminal, with a button that copies it.
pub fn command_line(doc: &mut Document, parent: NodeId, id: &str, command: &str) -> NodeId {
    let line = element(doc, parent, Tag::Div, "frm-command");
    let code = text_element(doc, line, Tag::Code, "", command);
    doc.set_attr(code, "id", id.to_owned());
    let command = command.to_owned();
    icon_button(
        doc,
        line,
        &format!("{id}-copy"),
        Icon::Copy,
        text::COPY.get(),
        move |doc| {
            doc.copy(command.clone());
            toast(doc, text::COPIED.get(), "");
        },
    );
    line
}

/// The element the fields of a dialog go into, before the dialog is open.
pub fn dialog_fields(doc: &mut Document, id: &str) -> NodeId {
    let fields = doc.create(Tag::Div);
    doc.add_class(fields, "form");
    doc.add_class(fields, "frm-dialog");
    doc.set_attr(fields, "id", id.to_owned());
    fields
}

/// What a button does.
pub type Action = Box<dyn Fn(&mut Document)>;

/// Opens `fields` in the dialog that edits the item `name`, or adds one under
/// the title `new`. `submit` saves and says whether the dialog closes; its
/// button is `#<prefix>-save`. An item that can go has `delete`.
pub fn edit_dialog(
    doc: &mut Document,
    prefix: &str,
    (name, new): (Option<&str>, &str),
    fields: NodeId,
    submit: impl Fn(&mut Document) -> bool + 'static,
    delete: Option<Action>,
) -> Option<DialogHandle> {
    let (title, verb) = match name {
        Some(name) => (text::edit_title(name), text::SAVE.get()),
        None => (new.to_owned(), text::ADD.get()),
    };
    let mut dialog = Dialog::new(title);
    if let Some(delete) = delete {
        dialog = dialog.button(text::DELETE.get(), Side::Lead, delete);
    }
    let dialog = open_form(doc, dialog, verb, fields, submit)?;
    if let Some(primary) = dialog.primary {
        doc.set_attr(primary, "id", format!("{prefix}-save"));
    }
    Some(dialog)
}

/// Drops the editor in `slot` once its dialog, which the owner may dismiss at
/// any time, is closed.
pub fn drop_closed<E>(
    doc: &Document,
    slot: &RefCell<Option<E>>,
    dialog: impl Fn(&E) -> DialogHandle,
) {
    slot.borrow_mut()
        .take_if(|editor| !dialog(editor).is_open(doc));
}

/// Asks before something that cannot be undone; the button names it.
pub fn confirm(
    doc: &mut Document,
    title: &str,
    body: &str,
    verb: &str,
    run: impl Fn(&mut Document) + 'static,
) {
    let Some(app) = doc.get_element_by_id("app") else {
        return;
    };
    let slot: Rc<Cell<Option<DialogHandle>>> = Rc::default();
    let own = Rc::clone(&slot);
    let handle = Dialog::new(title)
        .subtitle(body)
        .alert()
        .danger(true)
        .size(DialogSize::Sm)
        .cancel(text::CANCEL.get())
        .primary(verb, move |doc| {
            run(doc);
            if let Some(dialog) = own.get() {
                dialog.close(doc);
            }
        })
        .open(doc, app);
    slot.set(Some(handle));
}

/// What a row of a list shows.
pub struct Item {
    pub id: String,
    pub name: String,
    pub meta: String,
    pub disabled: bool,
}

/// The nodes [`update_row`] writes into.
pub struct ItemRow {
    name: NodeId,
    meta: NodeId,
    enabled: SwitchHandle,
}

/// The row of a list's item: its name, a line about it, its switch and the
/// button that opens it, as a click on the words does. Its ids start with
/// `prefix`.
pub fn item_row(
    doc: &mut Document,
    prefix: &str,
    item: &Item,
    enable: impl Fn(&mut Document, bool) + 'static,
    edit: impl Fn(&mut Document) + Clone + 'static,
) -> (NodeId, ItemRow) {
    let row = doc.create(Tag::Div);
    doc.add_class(row, "frm-line");
    doc.set_attr(row, "id", format!("{prefix}-{}", item.id));
    let words = element(doc, row, Tag::Div, "frm-words");
    let name = element(doc, words, Tag::Span, "frm-item-name");
    let meta = element(doc, words, Tag::Span, "frm-item-meta");
    let enabled = toggle(
        doc,
        row,
        &format!("{prefix}-on-{}", item.id),
        &text::enable(&item.name),
        enable,
    );
    let click = edit.clone();
    doc.on(words, EventKind::Click, move |doc, _| click(doc));
    button(
        doc,
        row,
        &format!("{prefix}-edit-{}", item.id),
        text::EDIT.get(),
        edit,
    );
    (
        row,
        ItemRow {
            name,
            meta,
            enabled,
        },
    )
}

pub fn update_row(doc: &mut Document, row: &mut ItemRow, item: &Item) {
    doc.set_text(row.name, &item.name);
    doc.set_text(row.meta, &item.meta);
    row.enabled.set_checked(doc, !item.disabled);
}

/// A set of toggle buttons; its value is the chosen ids, one a line.
#[derive(Clone)]
pub struct Checks(Rc<ChecksState>);

struct ChecksState {
    host: NodeId,
    prefix: String,
    chosen: RefCell<BTreeSet<String>>,
    items: RefCell<Vec<(String, String)>>,
    changed: Box<dyn Fn(&mut Document)>,
}

impl Checks {
    pub fn new(
        doc: &mut Document,
        parent: NodeId,
        prefix: &str,
        changed: impl Fn(&mut Document) + 'static,
    ) -> Self {
        let host = element(doc, parent, Tag::Div, "frm-chips");
        doc.set_attr(host, "id", prefix.to_owned());
        doc.set_attr(host, "role", "group");
        Self(Rc::new(ChecksState {
            host,
            prefix: prefix.to_owned(),
            chosen: RefCell::default(),
            items: RefCell::default(),
            changed: Box::new(changed),
        }))
    }

    /// The boxes to show, each `(id, label)`.
    pub fn items(&self, doc: &mut Document, items: Vec<(String, String)>) {
        if *self.0.items.borrow() == items {
            return;
        }
        for child in doc.children(self.0.host).to_vec() {
            doc.remove(child);
        }
        for (id, label) in &items {
            let chip = text_element(doc, self.0.host, Tag::Button, "frm-chip", label);
            doc.set_attr(chip, "id", format!("{}-{id}", self.0.prefix));
            let state = Rc::downgrade(&self.0);
            let id = id.clone();
            doc.on(chip, EventKind::Click, move |doc, _| {
                let Some(state) = state.upgrade() else {
                    return;
                };
                {
                    let mut chosen = state.chosen.borrow_mut();
                    if !chosen.remove(&id) {
                        chosen.insert(id.clone());
                    }
                }
                Checks(Rc::clone(&state)).paint(doc);
                (state.changed)(doc);
            });
        }
        *self.0.items.borrow_mut() = items;
        self.paint(doc);
    }

    pub fn chosen(&self) -> BTreeSet<String> {
        self.0.chosen.borrow().clone()
    }

    fn paint(&self, doc: &mut Document) {
        let chosen = self.0.chosen.borrow();
        let chips = doc.children(self.0.host).to_vec();
        for (chip, (id, _)) in chips.into_iter().zip(self.0.items.borrow().iter()) {
            let on = chosen.contains(id);
            doc.toggle_class(chip, "on", on);
            doc.set_attr(chip, "aria-pressed", if on { "true" } else { "false" });
        }
    }
}

impl Control for Checks {
    fn value(&self, _doc: &Document) -> String {
        join_lines(&*self.0.chosen.borrow())
    }

    fn set(&self, doc: &mut Document, value: &str) {
        *self.0.chosen.borrow_mut() = lines(value).into_iter().collect();
        self.paint(doc);
    }
}

/// One of several buttons; its value is the chosen one's.
#[derive(Clone)]
pub struct Radios(Rc<RadiosState>);

struct RadiosState {
    buttons: Vec<(String, NodeId)>,
    chosen: RefCell<String>,
}

impl Radios {
    /// Buttons for `values`, with the ids `<prefix>-<value>`; `fill` draws
    /// each.
    pub fn new(
        doc: &mut Document,
        parent: NodeId,
        prefix: &str,
        class: &str,
        values: &[&str],
        mut fill: impl FnMut(&mut Document, NodeId, usize),
    ) -> Self {
        let host = element(doc, parent, Tag::Div, class);
        doc.set_attr(host, "id", prefix.to_owned());
        doc.set_attr(host, "role", "radiogroup");
        let buttons = values
            .iter()
            .enumerate()
            .map(|(at, &value)| {
                let button = element(doc, host, Tag::Button, "frm-radio");
                doc.set_attr(button, "id", format!("{prefix}-{value}"));
                doc.set_attr(button, "role", "radio");
                fill(doc, button, at);
                (value.to_owned(), button)
            })
            .collect();
        let radios = Self(Rc::new(RadiosState {
            buttons,
            chosen: RefCell::default(),
        }));
        for at in 0..radios.0.buttons.len() {
            let button = radios.0.buttons[at].1;
            let state = Rc::downgrade(&radios.0);
            doc.on(button, EventKind::Click, move |doc, _| {
                if let Some(state) = state.upgrade() {
                    let value = state.buttons[at].0.clone();
                    Radios(state).set(doc, &value);
                }
            });
            let state = Rc::downgrade(&radios.0);
            doc.on(button, EventKind::KeyDown, move |doc, ev| {
                let step = match ev.key {
                    Some(Key::Down | Key::Right) => 1,
                    Some(Key::Up | Key::Left) => -1,
                    _ => return,
                };
                ev.prevent();
                if let Some(state) = state.upgrade() {
                    let count = state.buttons.len();
                    let next = (at + count).saturating_add_signed(step) % count;
                    let (value, node) = state.buttons[next].clone();
                    Radios(state).set(doc, &value);
                    doc.focus(node);
                }
            });
        }
        radios.set(doc, "");
        radios
    }
}

impl Control for Radios {
    fn value(&self, _doc: &Document) -> String {
        self.0.chosen.borrow().clone()
    }

    fn set(&self, doc: &mut Document, value: &str) {
        value.clone_into(&mut self.0.chosen.borrow_mut());
        for (at, (own, button)) in self.0.buttons.iter().enumerate() {
            let on = own == value;
            doc.toggle_class(*button, "on", on);
            doc.set_attr(*button, "aria-checked", if on { "true" } else { "false" });
            // The chosen button is the group's Tab stop.
            let stop = on || (value.is_empty() && at == 0);
            doc.set_attr(*button, "tabindex", if stop { "0" } else { "-1" });
        }
    }
}

/// An ordered choice out of a set: the chosen ones reorder by dragging their
/// handle or with ↑↓ on it; the rest are added with a click. Its value is the
/// chosen ids, one a line.
#[derive(Clone)]
pub struct Order(Rc<OrderState>);

struct OrderState {
    prefix: String,
    list: NodeId,
    empty: NodeId,
    others: NodeId,
    chosen: RefCell<Vec<String>>,
    /// Every id there is, with its name.
    items: RefCell<Vec<(String, String)>>,
    rows: RefCell<Keyed<NodeId>>,
    adds: RefCell<Keyed<()>>,
    /// The row being dragged.
    dragged: RefCell<Option<String>>,
    changed: OrderChanged,
}

type OrderChanged = Box<dyn Fn(&mut Document, &[String])>;

impl Order {
    /// `none` is said when nothing is chosen. `changed` runs after a change
    /// made here.
    pub fn new(
        doc: &mut Document,
        parent: NodeId,
        prefix: &str,
        none: &str,
        changed: impl Fn(&mut Document, &[String]) + 'static,
    ) -> Self {
        let host = element(doc, parent, Tag::Div, "frm-order");
        doc.set_attr(host, "id", prefix.to_owned());
        let list = element(doc, host, Tag::Div, "frm-order-list");
        let empty = text_element(doc, host, Tag::P, "frm-hint", none);
        let others = element(doc, host, Tag::Div, "frm-chips");
        Self(Rc::new(OrderState {
            prefix: prefix.to_owned(),
            list,
            empty,
            others,
            chosen: RefCell::default(),
            items: RefCell::default(),
            rows: RefCell::default(),
            adds: RefCell::default(),
            dragged: RefCell::default(),
            changed: Box::new(changed),
        }))
    }

    pub fn chosen(&self) -> Vec<String> {
        self.0.chosen.borrow().clone()
    }

    pub fn items(&self, doc: &mut Document, items: Vec<(String, String)>) {
        if *self.0.items.borrow() != items {
            *self.0.items.borrow_mut() = items;
            self.paint(doc);
        }
    }

    /// Moves `id` to the place `to` and reports it.
    fn move_to(&self, doc: &mut Document, id: &str, to: usize) -> bool {
        let moved = {
            let mut chosen = self.0.chosen.borrow_mut();
            match chosen.iter().position(|held| held == id) {
                Some(from) if from != to && to < chosen.len() => {
                    let item = chosen.remove(from);
                    chosen.insert(to, item);
                    true
                }
                _ => false,
            }
        };
        if moved {
            self.paint(doc);
        }
        moved
    }

    fn report(&self, doc: &mut Document) {
        let chosen = self.chosen();
        (self.0.changed)(doc, &chosen);
    }

    fn paint(&self, doc: &mut Document) {
        let state = &self.0;
        let items = state.items.borrow();
        let name = |id: &str| {
            items
                .iter()
                .find(|(held, _)| held == id)
                .map_or_else(|| id.to_owned(), |(_, name)| name.clone())
        };
        let chosen: Vec<(usize, String)> =
            state.chosen.borrow().iter().cloned().enumerate().collect();
        state.rows.borrow_mut().sync(
            doc,
            state.list,
            &chosen,
            |(_, id)| id,
            |doc, (_, id)| self.build_row(doc, id, &name(id)),
            |doc, _, at_node, (at, _)| doc.set_text(*at_node, &(at + 1).to_string()),
        );
        show(doc, state.empty, chosen.is_empty());
        let others: Vec<(String, String)> = items
            .iter()
            .filter(|(id, _)| !chosen.iter().any(|(_, held)| held == id))
            .cloned()
            .collect();
        state.adds.borrow_mut().sync(
            doc,
            state.others,
            &others,
            |(id, _)| id,
            |doc, (id, label)| {
                let add = doc.create(Tag::Button);
                doc.add_class(add, "frm-chip");
                doc.add_class(add, "add");
                doc.set_attr(add, "id", format!("{}-add-{id}", state.prefix));
                doc.set_attr(add, "aria-label", text::order_add(label));
                doc.append_text(add, &format!("+ {label}"));
                let order = Rc::downgrade(state);
                let id = id.clone();
                doc.on(add, EventKind::Click, move |doc, _| {
                    if let Some(state) = order.upgrade() {
                        let order = Order(state);
                        order.0.chosen.borrow_mut().push(id.clone());
                        order.paint(doc);
                        order.report(doc);
                    }
                });
                (add, ())
            },
            |_, _, (), _| {},
        );
    }

    fn build_row(&self, doc: &mut Document, id: &str, name: &str) -> (NodeId, NodeId) {
        let prefix = &self.0.prefix;
        let item = doc.create(Tag::Div);
        doc.add_class(item, "frm-order-item");
        doc.set_attr(item, "id", format!("{prefix}-row-{id}"));
        doc.set_attr(item, "data-id", id.to_owned());
        let grip = element(doc, item, Tag::Button, "frm-grip");
        let grip_id = format!("{prefix}-grip-{id}");
        doc.set_attr(grip, "id", grip_id);
        doc.set_attr(grip, "aria-label", text::order_grip(name));
        doc.set_attr(grip, "title", text::ORDER_GRIP_HINT.get());
        brayer::icons::IconHandle::mount(Icon::Grip, doc, grip);
        let at = element(doc, item, Tag::Span, "frm-order-at");
        text_element(doc, item, Tag::Span, "frm-order-name", name);

        let state = Rc::downgrade(&self.0);
        let own = id.to_owned();
        doc.on(grip, EventKind::KeyDown, move |doc, ev| {
            let step: isize = match ev.key {
                Some(Key::Up) => -1,
                Some(Key::Down) => 1,
                _ => return,
            };
            ev.prevent();
            let Some(state) = state.upgrade() else {
                return;
            };
            let order = Order(state);
            let from = order.0.chosen.borrow().iter().position(|held| *held == own);
            if let Some(to) = from.and_then(|from| from.checked_add_signed(step))
                && order.move_to(doc, &own, to)
            {
                doc.focus(grip);
                order.report(doc);
            }
        });

        // A drag follows the pointer and is reported once, where it ends.
        let state = Rc::downgrade(&self.0);
        let own = id.to_owned();
        let started: Rc<RefCell<Vec<String>>> = Rc::default();
        let before = Rc::clone(&started);
        doc.on(grip, EventKind::PointerDown, move |doc, ev| {
            let Some(state) = state.upgrade() else {
                return;
            };
            ev.prevent();
            doc.set_pointer_capture(grip);
            doc.focus(grip);
            before.borrow_mut().clone_from(&state.chosen.borrow());
            *state.dragged.borrow_mut() = Some(own.clone());
        });
        let state = Rc::downgrade(&self.0);
        doc.on(grip, EventKind::PointerMove, move |doc, ev| {
            let Some(state) = state.upgrade() else {
                return;
            };
            let Some(dragged) = state.dragged.borrow().clone() else {
                return;
            };
            let Some(hit) = doc.hit_test(ev.x, ev.y) else {
                return;
            };
            let over = std::iter::once(hit)
                .chain(doc.ancestors(hit))
                .find(|&node| doc.parent(node) == Some(state.list));
            let Some(to) =
                over.and_then(|node| doc.children(state.list).iter().position(|&c| c == node))
            else {
                return;
            };
            Order(state).move_to(doc, &dragged, to);
        });
        for kind in [EventKind::PointerUp, EventKind::PointerCancel] {
            let state = Rc::downgrade(&self.0);
            let before = Rc::clone(&started);
            doc.on(grip, kind, move |doc, _| {
                let Some(state) = state.upgrade() else {
                    return;
                };
                if state.dragged.borrow_mut().take().is_some()
                    && *before.borrow() != *state.chosen.borrow()
                {
                    Order(state).report(doc);
                }
            });
        }

        let state = Rc::downgrade(&self.0);
        let own = id.to_owned();
        icon_button(
            doc,
            item,
            &format!("{prefix}-drop-{id}"),
            Icon::X,
            &text::order_drop(name),
            move |doc| {
                if let Some(state) = state.upgrade() {
                    let order = Order(state);
                    order.0.chosen.borrow_mut().retain(|held| *held != own);
                    order.paint(doc);
                    order.report(doc);
                }
            },
        );
        (item, at)
    }
}

impl Control for Order {
    fn value(&self, _doc: &Document) -> String {
        join_lines(&*self.0.chosen.borrow())
    }

    fn set(&self, doc: &mut Document, value: &str) {
        *self.0.chosen.borrow_mut() = lines(value);
        self.paint(doc);
    }
}

/// The non-blank lines, trimmed.
pub fn lines(value: &str) -> Vec<String> {
    value
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

pub fn join_lines<'a>(items: impl IntoIterator<Item = &'a String>) -> String {
    let mut joined = String::new();
    for item in items {
        if !joined.is_empty() {
            joined.push('\n');
        }
        joined.push_str(item);
    }
    joined
}

/// `KEY=VALUE` lines, as environments and options are typed.
pub fn pairs(value: &str) -> Result<BTreeMap<String, String>, String> {
    lines(value)
        .into_iter()
        .map(|line| match line.split_once('=') {
            Some((key, value)) if !key.trim().is_empty() => {
                Ok((key.trim().to_owned(), value.trim().to_owned()))
            }
            _ => Err(text::not_a_pair(&line)),
        })
        .collect()
}

pub fn join_pairs(map: &BTreeMap<String, String>) -> String {
    let lines: Vec<String> = map.iter().map(|(k, v)| format!("{k}={v}")).collect();
    lines.join("\n")
}

/// A whole number of at least `least`.
pub fn whole<N: std::str::FromStr + PartialOrd + std::fmt::Display>(
    value: &str,
    least: N,
) -> Result<N, String> {
    match value.trim().parse::<N>() {
        Ok(number) if number >= least => Ok(number),
        _ => Err(text::not_a_number(&least.to_string())),
    }
}

/// [`whole`], or nothing for an empty field.
pub fn optional_whole<N: std::str::FromStr + PartialOrd + std::fmt::Display>(
    value: &str,
    least: N,
) -> Result<Option<N>, String> {
    if value.trim().is_empty() {
        Ok(None)
    } else {
        whole(value, least).map(Some)
    }
}

pub fn number_text<N: std::fmt::Display>(number: Option<N>) -> String {
    number.map(|n| n.to_string()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use brayer::ui::Document;

    use super::*;

    fn form(doc: &mut Document) -> (Form<String>, FieldHandle, NodeId) {
        let host = doc.body();
        let mut form = Form::<String>::default();
        let field = form.text(
            doc,
            host,
            ("name", "名称", ""),
            "",
            |value| value.clone(),
            |value, typed| {
                typed.clone_into(value);
                Ok(())
            },
        );
        let note = doc.get_element_by_id("name-note").expect("a note");
        (form, field, note)
    }

    #[test]
    fn a_change_elsewhere_keeps_what_was_typed_and_says_so() {
        let mut doc = Document::default();
        let (mut form, field, note) = form(&mut doc);
        form.merge(&mut doc, &"阿哲".to_owned());
        assert_eq!(field.value(&doc), "阿哲");

        form.merge(&mut doc, &"老王".to_owned());
        assert_eq!(
            field.value(&doc),
            "老王",
            "nothing was typed, so it follows"
        );
        assert!(doc.attr(note, "hidden").is_some());

        field.set_value(&mut doc, "小李");
        form.merge(&mut doc, &"大刘".to_owned());
        assert_eq!(field.value(&doc), "小李");
        assert_eq!(doc.text_content(note), text::CHANGED_ELSEWHERE.get());
        assert!(doc.attr(note, "hidden").is_none());
    }

    #[test]
    fn the_echo_of_a_save_is_not_a_change_elsewhere() {
        let mut doc = Document::default();
        let (mut form, field, note) = form(&mut doc);
        form.merge(&mut doc, &"阿哲".to_owned());
        field.set_value(&mut doc, "小李");
        let saved = form.submit(&mut doc, &"阿哲".to_owned()).expect("valid");
        assert_eq!(saved, "小李");
        field.set_value(&mut doc, "小李子");
        form.merge(&mut doc, &saved);
        assert_eq!(field.value(&doc), "小李子");
        assert!(doc.attr(note, "hidden").is_some());
    }
}
