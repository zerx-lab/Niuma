//! Niuma, the owner's window onto a team of AI agents.

mod access;
mod agent;
mod card;
mod carry;
mod compose;
mod demo;
mod feed;
mod follow;
mod github;
mod hostkeys;
mod hub;
mod lightbox;
mod markdown;
mod notify;
mod output;
mod pages;
mod panels;
mod shell;
mod state;
mod text;
mod tiles;
mod ui;

use std::path::PathBuf;

use niuma_core::Language;

#[cfg(not(target_os = "android"))]
use brayer::kit::chrome::controls::WindowControls;
use brayer::{
    kit::{self, ToastLevel, toast_level},
    prelude::*,
    sheet, theme,
    ui::{InputEvent, NodeId},
    window::{
        Chrome, Clipboard, Image, Service, read_clipboard,
        system::{self, Call, DialogResult, HasSystem, OpenDialog, System, SystemEvent},
    },
};

use crate::{
    access::{Access, Permission},
    demo::Demo,
    feed::Incoming,
    shell::{Intent, Request},
    state::Backend,
};

/// The clipboard's own PNG, by its name on macOS, Linux and Windows.
const PNG_FLAVORS: [&str; 3] = ["public.png", "image/png", "PNG"];

/// Where macOS lets the owner allow this app's notifications.
const NOTIFICATION_SETTINGS: &str =
    "x-apple.systempreferences:com.apple.Notifications-Settings.extension?id=com.zerxlab.niuma";

pub struct Niuma {
    doc: Document,
    frame: shell::Frame,
    /// Minimize, maximize and close, where the system draws none.
    #[cfg(not(target_os = "android"))]
    controls: WindowControls,
    system: System,
    /// A notification that cannot be posted is said once.
    told_unsent: bool,
}

impl Niuma {
    /// Does what the frame cannot do by itself.
    fn carry_out(&mut self) {
        for request in self.frame.take_requests() {
            match request {
                Request::Notify(notification) => self.system.notify(notification),
                Request::NotificationSettings => self.system.open_url(NOTIFICATION_SETTINGS),
                // The address can come from outside: only what a browser or a
                // mail program takes is opened.
                Request::OpenUrl(url) => {
                    if ["https://", "http://", "mailto:"]
                        .iter()
                        .any(|scheme| url.starts_with(scheme))
                    {
                        self.system.open_url(url);
                    }
                }
                Request::PickFiles(node) => self.pick_files(node),
            }
        }
    }

    fn pick_files(&mut self, node: NodeId) {
        let pick = OpenDialog {
            multiple: true,
            ..OpenDialog::default()
        };
        self.system
            .open_dialog_then(pick, move |app: &mut Self, result| {
                if let DialogResult::Open { files, .. } = result
                    && !files.is_empty()
                {
                    app.doc.emit(node, Incoming::Paths(files));
                }
            });
    }
}

impl Doc for Niuma {
    const SERVICES: &'static [Service] = &[system::service::<Self>()];

    fn ui(&mut self) -> &mut Document {
        &mut self.doc
    }

    fn preferences(&mut self, system: Preferences) -> Preferences {
        self.frame.follow(&mut self.doc, system.dark);
        system
    }

    fn waker(&mut self, wake: Wake) {
        self.frame.connect(wake);
    }

    fn tick(&mut self, now_ms: f64) -> bool {
        self.frame.tick(&mut self.doc, now_ms);
        self.carry_out();
        false
    }

    fn refresh(&mut self) {
        self.frame.refresh(&mut self.doc);
        self.carry_out();
    }

    /// The title bar dims with its window, as the system's own do.
    fn window_focus(&mut self, focused: bool) {
        let root = self.doc.root();
        self.doc.toggle_class(root, "inactive", !focused);
        if focused {
            self.frame.focused();
        }
    }

    /// macOS keeps its traffic lights, centered in the bar's first row;
    /// on Linux and Windows the app draws the window's buttons. A phone's
    /// window has neither.
    #[cfg(not(target_os = "android"))]
    fn sync(&mut self, host: &mut Host) {
        let native = cfg!(target_os = "macos");
        if native {
            host.set_titlebar_height(self.frame.titlebar_height(&mut self.doc));
            let root = self.doc.root();
            let lights = host.traffic_lights_inset() > 0.0;
            self.doc.toggle_class(root, "native-lights", lights);
        }
        if self.controls.apply(&mut self.doc, host, native) {
            host.close();
        }
    }

    /// Files and pictures pasted into a composer become its attachments.
    fn paste(&mut self, clipboard: &dyn Clipboard) -> bool {
        let Some(field) = self.doc.focused() else {
            return false;
        };
        let attaches = std::iter::once(field)
            .chain(self.doc.ancestors(field))
            .any(|node| self.doc.attr(node, "data-attach").is_some());
        if !attaches {
            return false;
        }
        match clipboard.detach() {
            Some(reader) => read_clipboard(
                &mut self.doc,
                field,
                reader,
                read_pasted,
                move |doc, pasted| land(doc, field, pasted),
            ),
            None => land(&mut self.doc, field, read_pasted(clipboard)),
        }
        true
    }
}

impl HasSystem for Niuma {
    fn system(&mut self) -> &mut System {
        &mut self.system
    }

    fn system_event(&mut self, event: &SystemEvent) {
        match event {
            SystemEvent::NotificationClicked { id, .. } => {
                self.system.activate_app();
                self.frame
                    .send(&mut self.doc, Intent::OpenNotification(id.clone()));
            }
            SystemEvent::Failed {
                call: Call::Notify(id),
                error,
            } if !self.told_unsent || notify::is_test(id) => {
                self.told_unsent = true;
                toast_level(
                    &mut self.doc,
                    ToastLevel::Error,
                    text::NOTIFY_UNSENT.get(),
                    &error.to_string(),
                );
            }
            _ => {}
        }
    }
}

enum Pasted {
    Files(Vec<PathBuf>),
    Image(Vec<u8>),
    Text(Option<String>),
}

fn read_pasted(clipboard: &dyn Clipboard) -> Pasted {
    let data = clipboard.data_undecoded();
    if !data.files.is_empty() {
        return Pasted::Files(data.files);
    }
    // A spreadsheet copies a picture of its cells beside their text.
    if data.text.is_none() {
        let png = clipboard
            .flavors(&PNG_FLAVORS)
            .into_iter()
            .next()
            .map(|(_, bytes)| bytes)
            .or_else(|| clipboard.data().image.as_ref().and_then(encode_png));
        if let Some(png) = png {
            return Pasted::Image(png);
        }
    }
    Pasted::Text(data.text)
}

fn encode_png(image: &Image) -> Option<Vec<u8>> {
    let pixels: Vec<u8> = image.pixels.iter().flat_map(|pixel| pixel.0).collect();
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, image.width, image.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().ok()?;
    writer.write_image_data(&pixels).ok()?;
    writer.finish().ok()?;
    Some(out)
}

/// Hands what was read to the composer `field` belongs to.
fn land(doc: &mut Document, field: NodeId, pasted: Pasted) {
    match pasted {
        Pasted::Files(files) => {
            doc.emit(field, Incoming::Paths(files));
        }
        Pasted::Image(png) => {
            let name = "image.png".to_owned();
            doc.emit(field, Incoming::Image { name, png });
        }
        // Only where it was asked for: the focus may have moved on.
        Pasted::Text(Some(text)) if doc.focused() == Some(field) => {
            doc.handle_input(InputEvent::Paste(text));
        }
        Pasted::Text(_) => {}
    }
}

/// The folder of this user's files: `$NIUMA_HOME`, else `~/.niuma`.
fn home() -> Option<PathBuf> {
    std::env::var_os("NIUMA_HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::home_dir().map(|home| home.join(".niuma")))
}

/// The value of `--url`.
fn url_argument(args: &[String]) -> Option<String> {
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == "--url" {
            return args.next().cloned();
        }
        if let Some(url) = arg.strip_prefix("--url=") {
            return Some(url.to_owned());
        }
    }
    None
}

fn window() -> WindowOptions {
    WindowOptions {
        title: "Niuma".into(),
        size: Size::new(1200.0, 760.0),
        min_size: Size::new(360.0, 480.0),
        chrome: if cfg!(target_os = "macos") {
            Chrome::Integrated
        } else {
            Chrome::Client
        },
        // Until the first layout is measured (`Niuma::sync`).
        titlebar_height: 61.0,
        // In line with the icons of the sidebar.
        traffic_lights_x: 16.0,
        ..WindowOptions::default()
    }
}

#[brayer::app(
    name = "niuma",
    id = "com.zerxlab.niuma",
    icon = "../assets/icon/niuma",
    window = window,
    value_flags = ["--url"],
    extensions = [
        kit::chrome::Chrome,
        brayer::window::system::Integration,
        hostkeys::HostKeys
    ],
    goldens = "goldens",
    harness,
    crate = brayer::window,
    harness_crate = brayer::harness
)]
pub fn boot(args: &[String], mode: Mode) -> Result<Niuma, String> {
    let mut doc = <Niuma as App>::new_ui();
    kit::install(&mut doc, &[&theme::GEIST]);
    markdown::install(&mut doc);
    doc.add_style(sheet!("app.css"));
    doc.add_style(sheet!("styles/shell.css"));
    doc.add_style(sheet!("styles/sidebar.css"));
    doc.add_style(sheet!("styles/pages.css"));
    doc.add_style(sheet!("styles/compose.css"));
    doc.add_style(sheet!("styles/feed.css"));
    doc.add_style(sheet!("styles/task.css"));
    doc.add_style(sheet!("styles/files.css"));
    doc.add_style(sheet!("styles/board.css"));
    doc.add_style(sheet!("styles/settings.css"));
    doc.add_style(sheet!("styles/automation.css"));
    doc.add_style(sheet!("styles/login.css"));
    doc.add_style(sheet!("styles/split.css"));
    doc.add_style(sheet!("styles/lightbox.css"));

    // An offscreen run is a test or a golden: it shows the demo, and neither
    // reads nor leaves anything on this machine.
    let headless = mode == Mode::Headless;
    let has = |flag: &str| args.iter().any(|arg| arg == flag);
    let demo = headless || has("--demo");
    let backend: Box<dyn Backend> = if !demo {
        let remote = hub::Remote::new(hub::Config {
            url: url_argument(args),
            file: home().map(|home| home.join("app.json")),
            daemon: hub::find_daemon(),
        });
        Box::new(remote.map_err(|error| error.to_string())?)
    } else if has("--signed-out") {
        Box::new(Demo::signed_out())
    } else {
        Box::new(Demo::new())
    };
    // The demo keeps its own file, so it cannot touch the real read marks.
    let prefs = home().filter(|_| !headless).map(|home| {
        home.join(if demo {
            "desktop-demo.json"
        } else {
            "desktop.json"
        })
    });
    // Until the settings say: offscreen it is Chinese on every machine.
    let language = if headless {
        Language::Zh
    } else {
        Language::of_locale(sys_locale::get_locale().as_deref())
    };
    let access = if !headless {
        Access::system()
    } else if has("--notifications=denied") {
        Access::fixed(Permission::Denied)
    } else if has("--notifications=unavailable") {
        Access::fixed(Permission::Unavailable)
    } else {
        Access::fixed(Permission::NotAsked)
    };
    let github = if demo {
        let fixtures = concat!(env!("CARGO_MANIFEST_DIR"), "/crates/niuma-github/fixtures");
        niuma_github::Source::Fixtures(fixtures.into())
    } else {
        niuma_github::Source::Gh
    };
    let frame = shell::Frame::mount(&mut doc, backend, prefs, language, access, github);
    Ok(Niuma {
        doc,
        frame,
        #[cfg(not(target_os = "android"))]
        controls: WindowControls::default(),
        system: System::default(),
        told_unsent: false,
    })
}

/// Where Android starts the app, on a thread of its own.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(activity: brayer::android::AndroidApp) {
    brayer::android::init(activity, c"niuma");
    let _ = main();
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use brayer::{
        harness::{Session, Viewport},
        ui::{NodeId, css::Length},
    };

    use super::*;
    use crate::feed::testing::{node, text_of};

    fn open() -> Session<Niuma> {
        open_with(&["--demo"])
    }

    fn open_with(args: &[&str]) -> Session<Niuma> {
        let args = args.iter().map(|&arg| arg.to_owned()).collect();
        let mut session = Session::<Niuma>::new(args).expect("a GPU");
        let viewport = Viewport {
            width: 1200.0,
            height: 760.0,
            scale: 1.0,
        };
        session
            .open("niuma", PathBuf::new(), viewport, false, "")
            .expect("boots");
        session
    }

    fn run(session: &mut Session<Niuma>, commands: &[&str]) {
        for command in commands {
            session.control(command).0.expect(command);
        }
    }

    fn id_of(doc: &Document, node: NodeId) -> String {
        doc.attr(node, "id")
            .and_then(|id| id.text())
            .map(|id| id.into_owned())
            .unwrap_or_default()
    }

    fn text(session: &mut Session<Niuma>, id: &str) -> String {
        let doc = session.app().ui();
        let node = doc.get_element_by_id(id).expect(id);
        doc.text_content(node)
    }

    /// Whether the element exists and nothing around it is hidden.
    fn shown(session: &mut Session<Niuma>, id: &str) -> bool {
        let doc = session.app().ui();
        doc.get_element_by_id(id).is_some_and(|node| {
            std::iter::once(node)
                .chain(doc.ancestors(node))
                .all(|node| doc.attr(node, "hidden").is_none())
        })
    }

    /// The ids of the rows under `node`, as they stand.
    fn rows(doc: &Document, node: NodeId, out: &mut Vec<String>) {
        let id = id_of(doc, node);
        if id.starts_with("row-") || id.starts_with("card-") {
            out.push(id);
        }
        for &child in doc.children(node) {
            rows(doc, child, out);
        }
    }

    /// Lets worker threads and the app's clock go on until the draft's files
    /// read `wanted`.
    fn wait_for_files(session: &mut Session<Niuma>, wanted: &str) {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            run(session, &["wait 100"]);
            let files = text(session, "composer-files");
            if files.contains(wanted) {
                return;
            }
            assert!(std::time::Instant::now() < until, "{files}");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[test]
    fn a_dropped_file_arrives_although_its_page_was_left() {
        let mut session = open();
        run(
            &mut session,
            &[
                "click \"#project-tern\"",
                "wait 300",
                "drop \"#composer\" file Cargo.toml",
                "click \"#nav-overview\"",
                "wait 300",
            ],
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
        run(
            &mut session,
            &["wait 300", "click \"#project-tern\"", "wait 300"],
        );
        // Its size stands where the progress was.
        wait_for_files(&mut session, " KB");
    }

    #[cfg(unix)]
    #[test]
    fn a_dropped_pipe_is_refused_and_does_not_hold_the_window() {
        let pipe = std::env::temp_dir().join(format!("niuma-pipe-{}", std::process::id()));
        let made = std::process::Command::new("mkfifo").arg(&pipe).status();
        assert!(made.expect("mkfifo").success());
        let mut session = open();
        let drop = format!("drop \"#composer\" file {}", pipe.display());
        run(
            &mut session,
            &["click \"#project-tern\"", "wait 300", &drop],
        );
        wait_for_files(&mut session, text::FILE_UNREADABLE.get());
        std::fs::remove_file(&pipe).expect("the pipe");
    }

    #[test]
    fn a_picture_of_a_message_opens_large_zooms_and_closes() {
        let mut session = open();
        run(
            &mut session,
            &[
                "click \"#project-tern\"",
                "wait 300",
                "drop \"#composer\" file docs/images/board.webp",
            ],
        );
        wait_for_files(&mut session, " KB");
        run(
            &mut session,
            &[
                "click \"#composer-send\"",
                "wait 2000",
                "click \"button.att-image\"",
                "wait 300",
            ],
        );
        assert!(shown(&mut session, "lightbox"));
        let fitted = text(&mut session, "lightbox-level");
        assert_eq!(fitted, text::ZOOM_FITTED.get());

        for zoom in [
            "click \"#lightbox-in\"",
            "dblclick 600 400",
            "wheel 0 -100 lines",
            "pinch 600 400 2",
            "key =",
        ] {
            run(&mut session, &["move 600 400", zoom]);
            assert!(
                text(&mut session, "lightbox-level").ends_with('%'),
                "{zoom}"
            );
            run(&mut session, &["key 0"]);
            assert_eq!(text(&mut session, "lightbox-level"), fitted, "{zoom}");
            // The next is no second click of a double one.
            run(&mut session, &["wait 1000"]);
        }

        // Two fingers on a trackpad move the picture, they do not zoom it.
        run(&mut session, &["move 600 400", "wheel 0 -100"]);
        assert_eq!(text(&mut session, "lightbox-level"), fitted);

        // On the picture a click does nothing, beside it one closes it.
        run(&mut session, &["click 600 400", "wait 300"]);
        assert!(shown(&mut session, "lightbox"));
        for done in ["click 30 400", "click 4 400", "key Escape"] {
            run(&mut session, &[done, "wait 500"]);
            assert!(!shown(&mut session, "lightbox"), "{done}");
            run(&mut session, &["click \"button.att-image\"", "wait 300"]);
            assert!(shown(&mut session, "lightbox"), "after {done}");
        }
    }

    #[test]
    fn how_diffs_are_drawn_outlives_the_app() {
        let prefs =
            std::env::temp_dir().join(format!("niuma-diff-prefs-{}.json", std::process::id()));
        // As a version before the setting left it.
        std::fs::write(&prefs, r#"{"github_width": 600.0}"#).expect("written");

        /// The app started anew, with the files of a pull request open.
        fn start(prefs: &std::path::Path) -> (Document, shell::Frame) {
            let mut doc = <Niuma as App>::new_ui();
            doc.set_viewport(1400.0, 860.0, 1.0);
            kit::install(&mut doc, &[&theme::GEIST]);
            let fixtures = concat!(env!("CARGO_MANIFEST_DIR"), "/crates/niuma-github/fixtures");
            let frame = shell::Frame::mount(
                &mut doc,
                Box::new(Demo::new()),
                Some(prefs.to_owned()),
                Language::Zh,
                Access::fixed(Permission::NotAsked),
                niuma_github::Source::Fixtures(fixtures.into()),
            );
            let files = "https://github.com/stencil-hq/tern/pull/91/files";
            frame.send(&mut doc, Intent::OpenUrl(files.to_owned()));
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while doc.query_all(".ghf-wrap").expect("a selector").is_empty() {
                assert!(std::time::Instant::now() < deadline, "no files");
                std::thread::sleep(std::time::Duration::from_millis(5));
                settle(&mut doc, &frame);
            }
            (doc, frame)
        }
        fn settle(doc: &mut Document, frame: &shell::Frame) {
            let now = doc.begin_frame(doc.now);
            let scrolling = doc.advance_frame(now);
            doc.run_callbacks();
            frame.refresh(doc);
            doc.finish_frame_time(scrolling);
        }
        let wrap = |doc: &Document| {
            let button = doc.query_all(".ghf-wrap").expect("a selector")[0];
            (
                button,
                doc.attr(button, "aria-pressed")
                    .and_then(|value| value.text().map(|text| text.into_owned())),
            )
        };

        let (mut doc, frame) = start(&prefs);
        let (button, pressed) = wrap(&doc);
        assert_eq!(pressed.as_deref(), Some("true"));
        doc.click(button);
        let split = doc
            .query_all(".ghf-lay button:nth-child(2)")
            .expect("a selector")[0];
        doc.click(split);
        settle(&mut doc, &frame);
        drop((doc, frame));

        let (doc, _frame) = start(&prefs);
        assert_eq!(wrap(&doc).1.as_deref(), Some("false"));
        let split = doc
            .query_all(".ghf-lay button:nth-child(2)")
            .expect("a selector")[0];
        assert!(doc.has_class(split, "on"));
        std::fs::remove_file(&prefs).expect("the preferences");
    }

    #[test]
    fn groups_follow_the_project_order_with_waiting_and_running_work_first() {
        let mut session = open();
        let doc = session.app().ui();
        let tern = doc.get_element_by_id("group-tern").expect("a group");
        let groups: Vec<String> = doc
            .children(doc.parent(tern).expect("in the list"))
            .iter()
            .map(|&group| id_of(doc, group))
            .collect();
        assert_eq!(
            groups,
            ["group-tern", "group-shop", "group-docs", "group-_none"]
        );

        let mut in_tern = Vec::new();
        rows(doc, tern, &mut in_tern);
        assert_eq!(
            in_tern[..4],
            ["card-D-0003", "card-D-0005", "row-T-0012", "row-T-0013"]
        );
        assert_eq!(text(&mut session, "overview-badge"), "4");
    }

    #[test]
    fn work_without_a_project_is_listed_under_ungrouped() {
        let mut session = open();
        assert!(text(&mut session, "project-_none").contains(text::UNGROUPED.get()));
        let doc = session.app().ui();
        let group = doc.get_element_by_id("group-_none").expect("a group");
        let mut held = Vec::new();
        rows(doc, group, &mut held);
        assert_eq!(held, ["row-T-0040"]);
    }

    #[test]
    fn folding_a_project_hides_its_rows() {
        let mut session = open();
        assert!(shown(&mut session, "row-T-0012"));
        run(&mut session, &["click \"#fold-tern\""]);
        assert!(!shown(&mut session, "row-T-0012"));
        assert!(!shown(&mut session, "card-D-0003"));
        assert!(
            shown(&mut session, "row-T-0022"),
            "other projects stay open"
        );
        run(&mut session, &["click \"#fold-tern\""]);
        assert!(shown(&mut session, "row-T-0012"));
    }

    #[test]
    fn archived_projects_and_their_tasks_are_absent() {
        let mut session = open();
        assert!(shown(&mut session, "group-tern"));
        let doc = session.app().ui();
        assert_eq!(doc.get_element_by_id("group-old-site"), None);
        assert_eq!(doc.get_element_by_id("row-T-0002"), None);
    }

    #[test]
    fn the_palette_opens_a_task() {
        let mut session = open();
        run(
            &mut session,
            &["key cmd+k", "type \"拖拽标签页\"", "key Enter", "wait 300"],
        );
        assert_eq!(
            text(&mut session, "page-title"),
            "修复 macOS 上拖拽标签页时闪烁"
        );
    }

    #[test]
    fn signing_in_takes_an_email_and_then_the_code() {
        let mut session = open_with(&["--demo", "--signed-out"]);
        assert_eq!(text(&mut session, "page-title"), text::LOGIN.get());
        run(&mut session, &["click \"#login-send\""]);
        assert_eq!(
            text(&mut session, "login-hub-error"),
            text::LOGIN_NO_HUB.get()
        );

        run(
            &mut session,
            &[
                "type \"niuma.example.workers.dev\"",
                "click \"#login-email\"",
                "type \"azhe@example.com\"",
                "key Enter",
                "wait 300",
            ],
        );
        assert_eq!(
            text(&mut session, "login-note"),
            text::LOGIN_SENT_EMAIL.get()
        );
        assert!(text(&mut session, "login-hub-url").contains("https://niuma.example.workers.dev"));
        assert!(!shown(&mut session, "login-resend"));
        run(&mut session, &["wait 61000"]);
        assert!(shown(&mut session, "login-resend"));

        run(
            &mut session,
            &[
                "click \"#login-code\"",
                "type \"00000000\"",
                "key Enter",
                "wait 300",
            ],
        );
        assert_eq!(
            text(&mut session, "login-code-error"),
            text::LOGIN_WRONG_CODE.get()
        );
        // Pasted as it stands in a mail, spaces and all.
        run(
            &mut session,
            &[
                "click \"#login-code\"",
                "key cmd+a",
                "type \" abcd efgh \"",
                "key Enter",
                "wait 300",
            ],
        );
        assert_eq!(text(&mut session, "page-title"), text::OVERVIEW.get());
        assert!(
            shown(&mut session, "row-T-0012"),
            "the data came with the login"
        );
    }

    /// The notification settings, with the system standing as `args` say.
    fn alerts(args: &[&str]) -> Session<Niuma> {
        let mut session = open_with(args);
        run(
            &mut session,
            &[
                "click \"#nav-settings\"",
                "wait 300",
                "click \"#section-notify\"",
                "wait 300",
            ],
        );
        session
    }

    fn posted(session: &mut Session<Niuma>) -> usize {
        let state = session.app().system.json();
        state["notifications"].as_array().map_or(0, Vec::len)
    }

    fn switched_on(session: &mut Session<Niuma>) -> bool {
        let switch = node(session, "notify-on");
        session.app().ui().has_class(switch, "on")
    }

    #[test]
    fn notifications_are_off_until_turned_on_and_can_be_tried() {
        let mut session = alerts(&["--demo"]);
        assert!(!switched_on(&mut session));
        assert!(!shown(&mut session, "notify-test"));

        run(&mut session, &["click \"#notify-on\"", "wait 300"]);
        assert!(switched_on(&mut session));
        assert_eq!(posted(&mut session), 0);
        run(&mut session, &["click \"#notify-test\"", "wait 300"]);
        assert_eq!(posted(&mut session), 1);

        run(&mut session, &["click \"#notify-on\"", "wait 300"]);
        assert!(!switched_on(&mut session));
        assert!(!shown(&mut session, "notify-test"));
    }

    #[test]
    fn a_refusal_of_the_system_leaves_notifications_off_and_says_so() {
        let mut session = alerts(&["--demo", "--notifications=denied"]);
        run(&mut session, &["click \"#notify-on\"", "wait 300"]);

        assert!(!switched_on(&mut session));
        assert!(shown(&mut session, "notify-open-settings"));
        assert!(!shown(&mut session, "notify-test"));
        assert_eq!(
            text_of(&mut session, "notify-state"),
            text::NOTIFY_DENIED.get()
        );
    }

    #[test]
    fn notifications_cannot_be_turned_on_where_there_are_none() {
        let mut session = alerts(&["--demo", "--notifications=unavailable"]);
        run(&mut session, &["click \"#notify-on\"", "wait 300"]);

        assert!(!switched_on(&mut session));
        assert_eq!(
            text_of(&mut session, "notify-state"),
            text::NOTIFY_UNAVAILABLE.get()
        );
    }

    #[test]
    fn the_bar_says_when_the_hub_is_out_of_reach() {
        let mut session = open_with(&["--demo", "--signed-out"]);
        assert!(!shown(&mut session, "offline"));
        run(
            &mut session,
            &[
                "type \"niuma.example.workers.dev\"",
                "click \"#login-email\"",
                "type \"azhe@example.com\"",
                "key Enter",
                "wait 300",
                "click \"#login-code\"",
                // The demo signs in with this code and then loses the stream.
                "type \"OFFLINE0\"",
                "key Enter",
                "wait 300",
            ],
        );
        assert!(shown(&mut session, "offline"));
        assert!(shown(&mut session, "row-T-0012"), "what was loaded stays");
    }

    #[test]
    fn enter_in_a_dialog_field_creates_once_and_leaves_the_dialog_closed() {
        let mut session = open();
        // The focus goes back to the button that opened the dialog: the same ⏎
        // must not press it.
        run(
            &mut session,
            &[
                "click \"#new-project\"",
                "wait 300",
                "type \"Blog\"",
                "click \"#project-slug\"",
                "type \"blog\"",
                "key Enter",
                "wait 300",
            ],
        );
        assert!(
            !shown(&mut session, "project-name"),
            "the dialog stays closed"
        );
        assert_eq!(text(&mut session, "page-title"), "Blog");

        run(
            &mut session,
            &[
                "click \"#page-new-task\"",
                "wait 300",
                "type \"写一篇发布说明\"",
                "key Enter",
                "wait 300",
            ],
        );
        assert!(
            !shown(&mut session, "task-title"),
            "the dialog stays closed"
        );
    }

    /// The title bar's empty parts move the window, its buttons do not, and
    /// nothing in it lies under the traffic lights.
    #[test]
    fn the_title_bar_moves_the_window_and_clears_the_traffic_lights() {
        const INSET: f32 = 84.0;
        let check = |session: &mut Session<Niuma>, first: &str, button: Option<&str>| {
            let doc = session.app().ui();
            let root = doc.root();
            doc.style(root).var("--tl-inset", Length::Px(INSET));
            let node = doc.query_all(first).expect("a selector")[0];
            let rect = doc.rect(node).raw();
            assert!(rect.x >= INSET, "{first} starts at {}", rect.x);
            let y = rect.center().y;
            assert!(doc.drag_region_at(INSET / 2.0, y), "left of {first}");
            if let Some(button) = button {
                let node = doc.query_all(button).expect("a selector")[0];
                let at = doc.rect(node).raw().center();
                assert!(!doc.drag_region_at(at.x, at.y), "{button} takes clicks");
            }
        };

        let mut session = open();
        check(&mut session, ".app-name", Some("#rest-menu"));
        check(&mut session, ".app-name", Some("#page-new-task"));
        run(&mut session, &["click \"#toggle-sidebar\"", "wait 300"]);
        check(&mut session, "#toggle-sidebar", Some("#toggle-sidebar"));
        run(&mut session, &["size 390 844", "wait 300"]);
        check(&mut session, "#toggle-sidebar", Some("#toggle-sidebar"));
        run(&mut session, &["click \"#toggle-sidebar\"", "wait 300"]);
        check(&mut session, ".app-name", Some("#rest-menu"));

        let mut session = open_with(&["--demo", "--signed-out"]);
        check(&mut session, "#page-title", None);
        run(&mut session, &["size 390 844", "wait 300"]);
        check(&mut session, "#page-title", None);
    }

    /// Dragging the edge of a side panel resizes it within its limits, far
    /// enough closes it, and opening it again brings the last width back.
    #[test]
    fn the_side_panels_resize_and_close_by_their_edge() {
        let rect = |session: &mut Session<Niuma>, id: &str| {
            let doc = session.app().ui();
            let node = doc.get_element_by_id(id).expect(id);
            doc.rect(node).raw()
        };
        let drag = |session: &mut Session<Niuma>, id: &str, by: f32| {
            let at = rect(session, id).center();
            let (down, over) = (
                format!("down {} {}", at.x, at.y),
                format!("move {} {}", at.x + by, at.y),
            );
            run(session, &[&down, &over, "up", "wait 400"]);
        };
        let near = |a: f32, b: f32| (a - b).abs() < 1.0;

        let mut session = open();
        let width = rect(&mut session, "side").w;
        drag(&mut session, "side-grip", 60.0);
        assert!(near(rect(&mut session, "side").w, width + 60.0));
        drag(&mut session, "side-grip", 900.0);
        let widest = rect(&mut session, "side").w;
        assert!(widest < 500.0, "{widest}");
        drag(&mut session, "side-grip", 60.0 + width - widest);
        drag(&mut session, "side-grip", -width);
        let side = rect(&mut session, "side");
        assert!(side.x + side.w <= 0.5, "the sidebar is out of the window");
        run(&mut session, &["click \"#toggle-sidebar\"", "wait 400"]);
        let side = rect(&mut session, "side");
        assert!(near(side.x, 0.0) && near(side.w, width + 60.0));
        run(&mut session, &["dblclick \"#side-grip\"", "wait 400"]);
        assert!(near(rect(&mut session, "side").w, width));

        run(&mut session, &["click \"#row-T-0012\"", "wait 400"]);
        let (facts, head) = (
            rect(&mut session, "task-side").w,
            rect(&mut session, "task-actions").w,
        );
        drag(&mut session, "facts-grip", -40.0);
        assert!(near(rect(&mut session, "task-side").w, facts + 40.0));
        assert!(near(rect(&mut session, "task-actions").w, head - 40.0));
        run(&mut session, &["click \"#toggle-facts\"", "wait 400"]);
        assert!(near(rect(&mut session, "task-side").w, 0.0));
        assert!(rect(&mut session, "task-actions").w > head);
        // Another task's page opens the way this one was left.
        run(&mut session, &["click \"#row-T-0014\"", "wait 400"]);
        assert!(near(rect(&mut session, "task-side").w, 0.0));
        run(&mut session, &["click \"#toggle-facts\"", "wait 400"]);
        assert!(near(rect(&mut session, "task-side").w, facts + 40.0));
    }

    #[test]
    fn choosing_a_row_closes_the_narrow_drawer() {
        let mut session = open();
        run(
            &mut session,
            &["size 390 844", "click \"#toggle-sidebar\"", "wait 300"],
        );
        let open_drawer = |session: &mut Session<Niuma>| {
            let doc = session.app().ui();
            let app = doc.get_element_by_id("app").expect("the frame");
            doc.has_class(app, "drawer-open")
        };
        assert!(open_drawer(&mut session));
        run(&mut session, &["click \"#row-T-0012\"", "wait 300"]);
        assert!(!open_drawer(&mut session));
        assert_eq!(
            text(&mut session, "page-title"),
            "修复 macOS 上拖拽标签页时闪烁"
        );
    }
}
