//! The forms of the settings, project settings and machines pages, driven as a
//! person drives them.

use brayer::{harness::Session, prelude::*};

use crate::{
    Niuma,
    feed::testing::{node, open, run, shown, text_of},
    text,
};

/// Opens a section of the settings.
fn section(id: &str) -> Session<Niuma> {
    let mut session = open(1400.0);
    let click = format!("click \"#section-{id}\"");
    run(
        &mut session,
        &["click \"#nav-settings\"", "wait 300", &click, "wait 300"],
    );
    session
}

/// Opens the settings of the demo project `tern`.
fn project() -> Session<Niuma> {
    let mut session = open(2400.0);
    run(
        &mut session,
        &[
            "click \"#project-tern\"",
            "wait 300",
            "click \"#project-settings\"",
            "wait 300",
        ],
    );
    session
}

fn value(session: &mut Session<Niuma>, id: &str) -> String {
    let node = node(session, id);
    session.app().ui().input_value(node).to_owned()
}

fn has_class(session: &mut Session<Niuma>, id: &str, class: &str) -> bool {
    let node = node(session, id);
    session.app().ui().has_class(node, class)
}

/// Replaces what the field `id` holds.
fn fill(session: &mut Session<Niuma>, id: &str, value: &str) {
    let (click, typed) = (format!("click \"#{id}\""), format!("type \"{value}\""));
    run(session, &[&click, "key cmd+a", &typed]);
}

fn click(session: &mut Session<Niuma>, id: &str) {
    run(session, &[&format!("click \"#{id}\""), "wait 300"]);
}

/// Leaves the page and comes back, so that it shows what was saved.
fn reopen(session: &mut Session<Niuma>, section: &str) {
    click(session, "section-notify");
    click(session, &format!("section-{section}"));
}

#[test]
fn changed_rest_hours_show_in_the_preview_and_are_saved() {
    let mut session = section("rest");
    let before = text_of(&mut session, "rest-preview");

    fill(&mut session, "rest-start-0", "01:00");
    assert_ne!(text_of(&mut session, "rest-preview"), before);

    click(&mut session, "rest-save");
    assert_eq!(text_of(&mut session, "rest-save-status"), text::SAVED.get());
    reopen(&mut session, "rest");
    assert_eq!(value(&mut session, "rest-start-0"), "01:00");
}

#[test]
fn a_change_of_language_writes_the_interface_again_on_the_same_page() {
    let mut session = section("general");
    let words = |session: &mut Session<Niuma>| {
        [
            "nav-settings",
            "page-title",
            "section-general",
            "general-save",
        ]
        .map(|id| text_of(session, id))
    };

    click(&mut session, "owner-language [data-m='en']");
    click(&mut session, "general-save");
    assert_eq!(
        words(&mut session),
        ["Settings", "Settings", "General", "Save"]
    );

    click(&mut session, "owner-language [data-m='zh']");
    click(&mut session, "general-save");
    assert_eq!(words(&mut session), ["设置", "设置", "通用", "保存"]);
}

#[test]
fn a_window_over_midnight_says_so() {
    let mut session = section("rest");

    fill(&mut session, "rest-start-0", "22:00");
    fill(&mut session, "rest-end-0", "06:00");
    assert!(shown(&mut session, "rest-overnight-0"));

    fill(&mut session, "rest-end-0", "23:00");
    assert!(!shown(&mut session, "rest-overnight-0"));
}

#[test]
fn a_time_that_is_none_is_refused_beside_its_window() {
    let mut session = section("rest");

    fill(&mut session, "rest-start-0", "25:00");
    click(&mut session, "rest-save");

    assert!(shown(&mut session, "rest-window-error-0"));
    assert_eq!(
        text_of(&mut session, "rest-save-status"),
        text::FORM_INVALID.get()
    );
    reopen(&mut session, "rest");
    assert_eq!(value(&mut session, "rest-start-0"), "23:00");
}

#[test]
fn a_runtime_moves_with_the_arrow_keys() {
    let mut session = section("runtimes");
    click(&mut session, "runtime-order-add-claude");
    click(&mut session, "runtime-order-add-codex");
    let order = |session: &mut Session<Niuma>| {
        let list = text_of(session, "runtime-order");
        (list.find("Claude Code"), list.find("Codex"))
    };
    let (claude, codex) = order(&mut session);
    assert!(claude < codex);

    let grip = node(&mut session, "runtime-order-grip-codex");
    session.app().ui().focus(grip);
    run(&mut session, &["key Up", "wait 300"]);

    let (claude, codex) = order(&mut session);
    assert!(codex < claude);
    reopen(&mut session, "runtimes");
    let (claude, codex) = order(&mut session);
    assert!(codex < claude);
}

#[test]
fn a_saved_secret_is_listed_by_name_and_never_shown() {
    let mut session = section("accounts");
    fill(&mut session, "secret-name", "OPENAI_KEY");
    fill(&mut session, "secret-value", "sk-very-secret");
    let field = node(&mut session, "secret-value");
    let kind = session.app().ui().attr(field, "type");
    assert_eq!(
        kind.and_then(|kind| kind.text()).as_deref(),
        Some("password")
    );

    click(&mut session, "secret-save");

    assert!(shown(&mut session, "secret-OPENAI_KEY"));
    assert_eq!(value(&mut session, "secret-value"), "");
    let body = session.app().ui().body();
    assert!(
        !session
            .app()
            .ui()
            .text_content(body)
            .contains("sk-very-secret")
    );
}

#[test]
fn a_member_added_through_the_form_joins_the_list() {
    let mut session = section("members");
    click(&mut session, "member-add");
    fill(&mut session, "member-id", "writer");
    fill(&mut session, "member-name", "Writer");
    fill(&mut session, "member-about", "Writes the docs");

    click(&mut session, "member-save");

    let row = text_of(&mut session, "member-writer");
    assert!(row.contains("Writer") && row.contains("Writes the docs"));
}

/// Chooses the option of a dropdown that starts with `label`, by typing it.
/// The wait is for the dropdown to forget what was typed.
fn choose(session: &mut Session<Niuma>, id: &str, label: &str) {
    let select = node(session, id);
    session.app().ui().focus(select);
    run(session, &[&format!("type \"{label}\""), "wait 2000"]);
}

#[test]
fn a_member_gets_its_own_runtime_and_model() {
    let mut session = section("members");
    click(&mut session, "member-edit-reviewer");
    choose(&mut session, "member-runtime", "Codex");
    fill(&mut session, "member-model", "gpt-5.2-codex");
    click(&mut session, "member-save");

    assert!(!shown(&mut session, "member-editor"));
    let row = text_of(&mut session, "member-reviewer");
    assert!(row.contains("Codex · gpt-5.2-codex"), "{row}");
    reopen(&mut session, "members");
    let row = text_of(&mut session, "member-reviewer");
    assert!(row.contains("Codex · gpt-5.2-codex"), "{row}");
}

#[test]
fn a_model_picked_with_enter_leaves_the_dialog_open() {
    let mut session = section("members");
    click(&mut session, "member-edit-engineer");
    click(&mut session, "member-model");
    run(
        &mut session,
        &["key Down", "key Down", "key Down", "key Enter", "wait 300"],
    );

    assert!(shown(&mut session, "member-editor"));
    assert_eq!(value(&mut session, "member-model"), "haiku");
}

#[test]
fn a_member_is_disabled_from_the_list() {
    let mut session = section("members");
    click(&mut session, "member-on-reviewer");
    reopen(&mut session, "members");

    let switch = node(&mut session, "member-on-reviewer");
    let on = session.app().ui().attr(switch, "aria-checked");
    assert_eq!(on.and_then(|on| on.text()).as_deref(), Some("false"));
    assert!(!shown(&mut session, "member-editor"));
}

#[test]
fn another_runtime_does_not_keep_the_model_of_the_one_before() {
    let mut session = section("members");
    click(&mut session, "member-edit-engineer");
    assert_eq!(value(&mut session, "member-model"), "opus");
    assert!(text_of(&mut session, "member-order-row-codex").contains("Codex"));

    choose(&mut session, "member-runtime", "Codex");
    assert_eq!(value(&mut session, "member-model"), "");
    assert!(!shown(&mut session, "member-order-row-codex"));

    choose(&mut session, "member-runtime", "Claude");
    assert_eq!(value(&mut session, "member-model"), "opus");
}

#[test]
fn a_runtime_is_added_edited_and_deleted_in_its_dialog() {
    let mut session = section("runtimes");
    click(&mut session, "runtime-add");
    fill(&mut session, "runtime-id", "mine");
    click(&mut session, "runtime-save");
    // Its command is missing.
    assert!(shown(&mut session, "runtime-command-error"));
    fill(&mut session, "runtime-command", "my-agent");
    click(&mut session, "runtime-save");
    assert!(!shown(&mut session, "runtime-editor"));

    click(&mut session, "runtime-edit-mine");
    fill(&mut session, "runtime-name", "My agent");
    click(&mut session, "runtime-save");
    assert!(text_of(&mut session, "runtime-mine").contains("My agent"));

    click(&mut session, "runtime-edit-mine");
    run(&mut session, &["click \".mdl-lead button\"", "wait 300"]);
    run(&mut session, &["key Enter", "wait 300"]);
    assert!(!shown(&mut session, "runtime-editor"));
    assert!(!shown(&mut session, "runtime-mine"));
}

#[test]
fn a_new_account_goes_on_to_its_sign_in_command() {
    let mut session = section("accounts");
    click(&mut session, "account-add");
    fill(&mut session, "account-id", "claude-work");
    click(&mut session, "account-save");

    assert!(!shown(&mut session, "account-editor"));
    let command = "CLAUDE_CONFIG_DIR=~/.niuma/accounts/claude-work claude auth login";
    assert_eq!(text_of(&mut session, "account-login"), command);
    run(&mut session, &["key Escape", "wait 300"]);
    assert!(!shown(&mut session, "account-login"));
    assert!(shown(&mut session, "account-claude-work"));
}

#[test]
fn the_sign_in_command_follows_the_accounts_runtime() {
    let mut session = section("accounts");
    click(&mut session, "account-edit-claude-main");
    assert!(text_of(&mut session, "account-login").contains("claude auth login"));

    choose(&mut session, "account-runtime", "Codex");
    assert!(text_of(&mut session, "account-login").contains("codex login"));
}

#[test]
fn an_mcp_server_is_renamed_in_its_dialog() {
    let mut session = section("runtimes");
    click(&mut session, "mcp-add");
    fill(&mut session, "mcp-name", "docs");
    fill(&mut session, "mcp-command", "npx");
    click(&mut session, "mcp-save");
    assert!(!shown(&mut session, "mcp-editor"));

    click(&mut session, "mcp-edit-docs");
    fill(&mut session, "mcp-name", "wiki");
    click(&mut session, "mcp-save");
    assert!(shown(&mut session, "mcp-wiki"));
    assert!(!shown(&mut session, "mcp-docs"));
}

#[test]
fn settings_that_arrive_leave_what_is_being_typed() {
    let mut session = section("general");
    fill(&mut session, "owner-name", "Ada");

    // The switch saves at once, and the settings come back.
    click(&mut session, "idle-enabled");

    assert_eq!(value(&mut session, "owner-name"), "Ada");
}

#[test]
fn a_projects_color_repository_and_own_rest_hours_are_saved() {
    let mut session = project();
    click(&mut session, "project-color-3");
    fill(&mut session, "project-repos", "Zerx-Lab/Tern");
    click(&mut session, "project-save");
    assert_eq!(
        text_of(&mut session, "project-save-status"),
        text::SAVED.get()
    );
    click(&mut session, "project-rest");

    click(&mut session, "nav-overview");
    click(&mut session, "project-tern");
    click(&mut session, "project-settings");

    assert!(has_class(&mut session, "project-color-3", "on"));
    assert_eq!(value(&mut session, "project-repos"), "zerx-lab/tern");
    assert!(shown(&mut session, "project-rest-preview"));
}

#[test]
fn the_machines_of_the_team_are_listed() {
    let mut session = open(1400.0);
    click(&mut session, "nav-hosts");

    assert!(text_of(&mut session, "host-mac-studio").contains(text::HOST_PRIMARY.get()));
    assert!(shown(&mut session, "host-nuc-linux"));
}
