# The app

The owner's window, in Brayer. `docs/architecture.md` has the wire types and routes; this file has the parts of the
app and what each may touch.

## Flow

A page never talks to the network. It sends `Intent::Ask(Box::new(Command::…))` through its `Link`; the backend answers
with `Message`s, `Store::apply` takes them, and `View::update` gets the `Changes`. `update` patches nodes; it never
rebuilds what a person may be typing in or have focused. Lists go through `ui::Keyed`.

`Demo` answers every command a page sends, with believable data that changes, so tests and goldens cover the page.

## Shared parts

| File | Interface |
|---|---|
| `src/markdown.rs` | `struct Markdown`; `Markdown::mount(doc, parent) -> Markdown`, `set(&mut self, doc, source: &str)`, `show(…, streaming: bool)` for a text that still grows: Tern's Markdown view, with highlighted code, diffs, Mermaid diagrams, SVG, math, tables and callouts. Scripts stay text, images are not loaded, links go through the shell. A bare address is a link among Chinese words too, and a commit's hash in backticks is one (`CommitLink`). Unchanged blocks keep their nodes, so a streamed text can be selected. |
| `src/output.rs` | What a tool call gave, drawn by its form: `read` tells a diff, a document and terminal text apart, `draw` shows it, `tail` gives the last lines of a running command. |
| `src/agent.rs` | `Agent::of_task`, `Agent::of_chat`: the runtime, model and thinking level work has or would start with; `AgentLine` shows them with the project in a composer's `lead`, and a click on it picks another model or thinking level: for the task, or for the chat in the settings. |
| `src/card.rs` | `struct Card`; `Card::mount(doc, parent, link, id: &str) -> Card`, `update(&mut self, doc, ctx: &Ctx, view: &DecisionView)`: a decision, menu or proposals card with its options, a free answer, its state once answered. |
| `src/feed.rs` | `struct Feed`; `Feed::mount(doc, parent, link, project: Option<&str>) -> Feed`, `update(&mut self, doc, ctx: &Ctx, changes)`: the messages of a channel with cards and task results in them, and the composer. |
| `src/compose.rs` | `struct ComposeBox`; `ComposeBox::mount(doc, parent, composer: Composer, send: &str) -> ComposeBox`: the box every message is written in. What belongs to the message (attach, runtime, a hint) goes into `lead`, the row before the send button. |
| `src/panels.rs` | `enum Panel` (`Sidebar`, `Facts`, `GitHub`, `Reports`) with its limits; `mount_grip(doc, node, link, panel)`: the edge that resizes it. The shell keeps width and visibility on this machine and puts them on `#app` as variables such as `--side-w` and classes such as `side-hidden`. |
| `src/lightbox.rs` | `open(doc, Shot)`: a picture large over the window, zoomed with the wheel, a pinch, a double click or the keys. The pictures of messages and of GitHub's pages open in it. |
| `src/shell.rs` | `set_about(doc, node, task, project)`: says which work the texts in a node are about. The shell looks for a commit named by its hash alone in the repositories linked next to it, then in those of that task and project. |
| `src/tiles.rs` | `Tiles`: the columns of tiles beside each other. Each `Tile` has its bar, its history (`Trail`) and its `View`; one is the current one. The same page may be in two tiles, so a view looks an element up by id with `ui::find_within` under its own root, never in the whole document. |
| `src/follow.rs` | `Follow::mount(doc, frame, scroller, contents, pinned)`: keeps the end of a scroller in sight until the reader scrolls up, and draws its scrollbar. `pin` goes to the end, `show` brings one node in sight. |
| `src/github.rs` | `Split`, the panel of GitHub beside the page, and `references`, the pull requests, issues and runs a task's key and texts name. The pages in it are `crates/niuma-github`. |
| `src/pages/tasks.rs` | `TaskRow` as used in lists: state dot, title, project dot when the list mixes projects, member, runtime, time or the reason it waits. |
| `src/pages/mod.rs` | `Mode` (`Main`, `Board`, `List`) is part of `Page::Overview` and `Page::Project`, so back and forward move between views too. |

## Title bar

The window has no title bar of the system's. The sidebar's head and the bar above the page take its place in the
theme's colors: their empty parts move the window, a double click zooms it. On macOS the system's traffic lights sit in
them, and `--tl-inset` is the room they need (0 in full screen). On Linux and Windows the app draws minimize, maximize
and close at the end of the bar (`html.csd`). Whatever goes into the bar and takes a click needs
`app-region: no-drag`; `shell.css` says so for buttons and segmented controls.

## Tiles

Several pages stand side by side. ⌘D and the button at the end of the bar give the right half of the current tile to a
new one, ⇧⌘D and ⌥ with the button the lower half. ⌘W closes the current tile, and the window when nothing else is
open. ⌥⌘ with an arrow goes to the tile on that side, and at the right to GitHub. With ⌘ a click on a row or a link
opens the page in a new tile. The edge between two tiles can be dragged; a double click makes both alike.

⌘Q, ⌘W without a tile to close, and on macOS ⌘H, ⌘M and ⌃⌘F belong to the window. `src/hostkeys.rs` hands them over
before the document sees them: without a focused text field a document keeps every key that one of its handlers saw,
prevented or not. On Linux and Windows, Ctrl+Q and Ctrl+W do the same.

A new tile starts on `Page::Pick`, a search over the pages, projects and tasks; what is chosen there, or in the
sidebar, takes its place. A row of the sidebar can be dragged to an edge of a tile, for a new tile there, or to its
middle, to open in it. With several tiles, a tile is moved by its bar the same way; in the middle of another the two
change places. The window is then moved by the sidebar's head and the edge around the tiles. `src/carry.rs` has the
dragging, `Tiles::shift` the move, which keeps the page as it is.

A line of the accent color at the top says which tile, or GitHub, has the focus, and the titles of the others are
dimmed. With one panel there is no line. The sidebar, the palette and the shortcuts act on the current tile; a task or
the team's channel that is already open in another one is gone to instead of opened again. A split that would leave a
tile less than 320px wide or 200px high is refused. Below 760px only the current tile shows.

## Scrolling

A scrollbar lies over the edge of what scrolls, not over the edge of the page, and shows while it scrolls or under the
pointer. What scrolls and has no `Follow` is listed in `SCROLLERS` in `shell.rs`.

A channel and a task open at their end; a task without a history opens at its top. The end is followed until the reader
scrolls up, and again once he is back at it. A click on a card that waits brings it in sight, also when its page is
already open.

## Side panels

The sidebar and the facts of a task are resized by dragging their edge or with the arrow keys on it; a double click
brings the default width back. Dragged to less than half of its least width, a panel closes. ⌘B and the buttons in the
bar open and close them with a short slide. Where the tile has less than 742px, the facts stand in the page instead
and do not close.

The list of reports is resized the same way, but does not close. In a tile of less than 560px it stands above the
report.

A pull request, an issue, an Actions run or a commit opens in a split at the right, from a task's facts and from any
text that links to it; with ⌥ a link opens in the browser. The split's edge can be dragged, it can take the page's
room, and below 1040px it lies over the page. Its width and how its diffs are drawn (side by side, wrapped) are kept
on this machine.

## Views

The overview and every project show the same work in three ways, chosen by a control in the header or with ⌘1, ⌘2,
⌘3. In a tile of less than 560px the control has a row of its own under the bar. The last view of the overview and of
each project is kept on this machine; the sidebar and the palette open that one (`Intent::Visit`). A link that needs a
certain view, such as a notification about a card, names it.

| View | Overview | Project |
|---|---|---|
| 1 | Inbox: only what needs the owner. Waiting cards by project (a quiet line when there are none), then what runs now, then what ended in the last 24 hours (at most 8). | Chat: the project's channel. |
| 2 | Board, with a second control for its columns: by status or by project (kept on this machine). | Board by status. |
| 3 | List of all tasks: search, project and state filters, more on scroll. | List of the project's tasks. |

The board's status columns are waiting for the owner (blocked, proposed), queued, active, waiting and ended (done,
failed, rejected in the last 7 days, with a link to the list when there are more). By project there is one column for
each project that is not archived and one for tasks without a project. A card opens its task; the arrows move between
cards and columns and Enter opens. In the columns by project the mouse drags a card to another project, which moves
the task there (with undo). Status columns take no drops: the scheduler owns the state.

## Pages

| Page | Content |
|---|---|
| Overview | The views above. Header: new task. |
| Project | The views above. Header: settings of the project, new task. |
| Team chat | The channel of the whole team, for what belongs to no project. Its own sidebar row under the overview. |
| Task | Title, state, facts, actions (cancel, retry, priority, project, member), body, then one history in the order things happened: messages, finished runs and the live transcript. The card when blocked is at its end. The page follows the end until the reader scrolls up; the composer stays at the bottom. Under the facts is the task's workspace on its machine: its size, whether it is in use, kept or removed, what changed in it, and its files. |
| File | A file of a task's workspace, read from its machine: the tree at the left, the text or why there is none at the right. |
| Project settings | Name, goal, color, repositories, checks, folders per machine, member, runtimes, parallel limit, own rest hours, webhooks, archive, delete. |
| Automation | Routines, GitHub webhook, generic hooks, deliveries with outcome and replay. |
| Reports | Files under `reports/`, rendered. |
| Hosts | Machines: load, `niumad` version with update and restart, runtimes with ACP version, accounts, running tasks, how to add one. |
| Settings | General, members, runtimes and MCP servers, accounts and secrets, rest hours, notifications, safety. Members, runtimes, MCP servers and accounts are lists; a dialog adds or edits one. Only installed runtimes are listed and offered; the other built-in ones are named under the list. |
| Login | Email, then the code. |

## Rules

- Texts are in Chinese and English and live in `src/text.rs`, in the section of the page's own name; no wording in
  page code. A `Text` without both does not build. The language is `settings.owner.language`; before the settings
  arrive it is the last one, else the system's. A change builds the shell and the page again, so what has to survive
  it lives in the shell, the store or the document's memory, not in a view.
- Styles of a page live in its own file under `src/styles/`. Theme variables only.
- A form saves as a whole with one accent button, shows what is wrong next to the field, and keeps what was typed when
  another machine changes the data meanwhile. A switch saves at once.
- Notifications are off until the owner turns them on in the settings, for each machine (`desktop.json`). Only that
  switch asks for the system's permission; while the system refuses, or the app runs outside a bundle on macOS, none
  are posted and the settings say why. The kinds to notify about are shared by all machines.
- Every state has a picture: loading, empty, error, long texts, narrow window. Scripts are in `goldens/<area>.txt`.
- Nothing is lost silently: deleting a project or a hook asks first and names what goes.
