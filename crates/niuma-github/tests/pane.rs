//! A pane mounted on the fixtures, opened by address as the app opens it.

use std::{
    cell::RefCell,
    path::Path,
    rc::Rc,
    thread,
    time::{Duration, Instant},
};

use niuma_github::{DiffLayout, Options, Pane, Repo, Source, Target};
use stencil_i18n::Locale;
use stencil_ui::{Document, NodeId};

struct App {
    doc: Document,
    pane: Pane,
    /// What the pane handed to `open_url`.
    opened: Rc<RefCell<Vec<String>>>,
    /// What the pane said about how diffs are drawn.
    diffs: Rc<RefCell<Vec<DiffLayout>>>,
}

impl App {
    fn new() -> Self {
        Self::with(DiffLayout::default())
    }

    fn with(diff: DiffLayout) -> Self {
        let mut doc = Document::new();
        doc.set_viewport(1000.0, 800.0, 1.0);
        let opened = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&opened);
        let diffs = Rc::new(RefCell::new(Vec::new()));
        let heard = Rc::clone(&diffs);
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures");
        let body = doc.body();
        let pane = Pane::mount(
            &mut doc,
            body,
            Options {
                source: Source::Fixtures(fixtures),
                locale: || Locale::EN,
                open_url: Box::new(move |_, url| sink.borrow_mut().push(url.to_owned())),
                changed: Box::new(|_| {}),
                diff,
                diff_changed: Box::new(move |_, diff| heard.borrow_mut().push(diff)),
                open_image: Rc::new(|_, _, _| {}),
            },
        );
        Self {
            doc,
            pane,
            opened,
            diffs,
        }
    }

    /// Runs frames until every answer landed and was drawn.
    fn settle(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut quiet = 0;
        while quiet < 5 {
            assert!(Instant::now() < deadline, "the pane never settled");
            let frame = self.doc.begin_frame(self.doc.now);
            let scrolling = self.doc.advance_frame(frame);
            self.doc.run_callbacks();
            self.pane.refresh(&mut self.doc);
            self.doc.finish_frame_time(scrolling);
            if self.pane.busy() {
                quiet = 0;
                thread::sleep(Duration::from_millis(1));
            } else {
                quiet += 1;
            }
        }
    }

    fn open(&mut self, url: &str) {
        let target = Target::parse(url).expect(url);
        self.pane.open(&mut self.doc, target);
        self.settle();
    }

    fn click(&mut self, selector: &str) {
        let node = self.doc.query_all(selector).expect("a selector")[0];
        self.doc.click(node);
        self.settle();
    }

    /// The text a reader sees: nothing under a hidden element.
    fn text(&self) -> String {
        let mut text = String::new();
        visible(&self.doc, self.doc.body(), &mut text);
        text
    }

    #[track_caller]
    fn sees(&self, wanted: &str) {
        let text = self.text();
        assert!(text.contains(wanted), "no {wanted:?} in {text:?}");
    }
}

fn visible(doc: &Document, node: NodeId, out: &mut String) {
    if doc.has_class(node, "gone") || doc.attr(node, "hidden").is_some() {
        return;
    }
    if doc.children(node).is_empty() {
        out.push_str(&doc.text_content(node));
        return;
    }
    for &child in doc.children(node) {
        visible(doc, child, out);
    }
    out.push(' ');
}

#[test]
fn a_change_to_how_diffs_are_drawn_is_told_and_taken_up_again() {
    let pressed = |app: &App| {
        let node = app.doc.query_all(".ghf-wrap").expect("a selector")[0];
        app.doc
            .attr(node, "aria-pressed")
            .and_then(|value| value.text().map(|text| text.into_owned()))
    };
    let files = "https://github.com/stencil-hq/tern/pull/91/files";
    let mut app = App::new();
    app.open(files);
    assert_eq!(pressed(&app).as_deref(), Some("true"));
    assert!(app.diffs.borrow().is_empty());

    app.click(".ghf-wrap");
    app.click(".ghf-lay button:nth-child(2)");
    let wanted = DiffLayout {
        split: true,
        wrap: false,
    };
    assert_eq!(app.diffs.borrow().last(), Some(&wanted));

    let mut next = App::with(wanted);
    next.open(files);
    assert_eq!(pressed(&next).as_deref(), Some("false"));
    assert!(next.diffs.borrow().is_empty());
}

/// `owner/name#91` does not say which of the two it is.
#[test]
fn an_issue_address_of_a_pull_request_shows_the_pull_request() {
    let mut app = App::new();
    app.open("https://github.com/stencil-hq/tern/issues/91");
    app.sees("feat(plugins): let a package ship its own svg icons");
    assert_eq!(
        app.pane.target(),
        Target::parse("https://github.com/stencil-hq/tern/pull/91")
    );
}

const SHA: &str = "5798e26d4036800f26ac9d6b7ffa5c69ea500905";

fn commit(repo: Repo, others: &[Repo]) -> Target {
    Target::Commit {
        repo,
        sha: SHA.to_owned(),
        others: others.to_vec(),
    }
}

#[test]
fn a_commit_shows_its_message_and_files_and_opens_from_its_pull_request() {
    let tern = Repo::new("stencil-hq", "tern");
    let mut app = App::new();
    app.open("https://github.com/stencil-hq/tern/pull/91/commits");
    app.click(".ghc-row .ghc-head");
    assert_eq!(app.pane.target(), Some(commit(tern, &[])));
    let headline = "plugins: read svg icons from a package's manifest";
    assert_eq!(app.pane.title(), format!("5798e26 {headline}"));
    for wanted in [
        headline,
        "Each package may name",
        "grace",
        "5 files",
        "wave.svg",
    ] {
        app.sees(wanted);
    }
    assert!(!app.text().contains("nerd.rs"));
    assert!(app.opened.borrow().is_empty());
}

#[test]
fn a_commit_is_shown_from_the_first_repository_that_has_it() {
    let tern = Repo::new("stencil-hq", "tern");
    let (one, two) = (Repo::new("azhe", "tern"), Repo::new("azhe", "shop"));
    let mut app = App::new();
    let wanted = commit(one.clone(), &[two.clone(), tern.clone()]);
    app.pane.open(&mut app.doc, wanted);
    app.settle();
    assert_eq!(app.pane.target(), Some(commit(tern, &[])));
    app.sees("plugins: read svg icons");

    // Nowhere: it says so, for the likeliest one.
    let nowhere = commit(one, &[two]);
    app.pane.clear(&mut app.doc);
    app.pane.open(&mut app.doc, nowhere.clone());
    app.settle();
    assert_eq!(app.pane.target(), Some(nowhere));
    app.sees("(HTTP 404)");
}

#[test]
fn a_file_viewed_in_a_pull_request_stays_open_in_its_commit() {
    let mut app = App::new();
    let folded = |app: &App| {
        let file = "[data-path='docs/src/reference/manifest.md'] > .ghf-body.gone";
        !app.doc.query_all(file).expect("a selector").is_empty()
    };
    let files = "https://github.com/stencil-hq/tern/pull/91/files";
    app.open(files);
    app.click("[data-path='docs/src/reference/manifest.md'] .ghf-viewed .cbx");
    assert!(folded(&app));
    app.open(&format!("https://github.com/stencil-hq/tern/commit/{SHA}"));
    assert!(!folded(&app));
    app.open(files);
    assert!(folded(&app));
}

#[test]
fn pages_open_by_address_and_back_returns() {
    let mut app = App::new();
    assert_eq!(app.pane.target(), None);

    let title = "feat(plugins): let a package ship its own svg icons";
    app.open("https://github.com/stencil-hq/tern/pull/91");
    app.sees(title);
    assert_eq!(app.pane.title(), format!("#91 {title}"));

    app.open("https://github.com/stencil-hq/tern/pull/91/files");
    app.sees("nerd.rs");
    app.sees("Load diff");

    let issue = "Windows client: QUIC handshake completes but the login never reaches the host";
    app.open("https://github.com/stencil-hq/tern/issues/86");
    app.sees(issue);
    assert_eq!(app.pane.title(), format!("#86 {issue}"));

    app.open("https://github.com/stencil-hq/tern/actions/runs/7000000001");
    app.sees(title);
    app.sees("Jobs");

    app.click(".gh-head .gh-tb-b");
    assert_eq!(
        app.pane.target(),
        Target::parse("https://github.com/stencil-hq/tern/issues/86")
    );
    app.sees(issue);

    app.click(".gh-head .gh-tb-b");
    assert_eq!(
        app.pane.target(),
        Target::parse("https://github.com/stencil-hq/tern/pull/91/files")
    );

    app.open("https://github.com/stencil-hq/tern/pulls");
    app.sees("fix(gfx): avoid gated shader loops on legacy AMD Metal drivers");

    app.open("https://github.com/stencil-hq/tern/issues");
    app.sees("Split panes lose their sizes after reattaching a session");

    app.open("https://github.com/stencil-hq/tern/actions");
    app.sees("perf(gfx): batch glyph uploads per frame");

    assert!(app.opened.borrow().is_empty());
    app.click(".gh-ext");
    assert_eq!(
        *app.opened.borrow(),
        ["https://github.com/stencil-hq/tern/actions"]
    );

    app.pane.clear(&mut app.doc);
    app.settle();
    assert_eq!(app.pane.target(), None);
    assert!(!app.text().contains("perf(gfx)"));
}
