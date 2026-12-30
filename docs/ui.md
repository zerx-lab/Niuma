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
| `src/markdown.rs` | `struct Markdown`; `Markdown::mount(doc, parent) -> Markdown`, `set(&mut self, doc, source: &str)`: headings, lists, task lists, quotes, code, tables, links, bold, italics, inline code. Text a page got from outside never becomes markup of its own. Unchanged blocks keep their nodes, so a streamed text can be selected. |
| `src/card.rs` | `struct Card`; `Card::mount(doc, parent, link, id: &str) -> Card`, `update(&mut self, doc, ctx: &Ctx, view: &DecisionView)`: a decision, menu or proposals card with its options, a free answer, its state once answered. |
| `src/feed.rs` | `struct Feed`; `Feed::mount(doc, parent, link, project: Option<&str>) -> Feed`, `update(&mut self, doc, ctx: &Ctx, changes)`: the messages of a channel with cards and task results in them, and the composer. |
| `src/pages/tasks.rs` | `TaskRow` as used in lists: state dot, title, project dot when the list mixes projects, member, runtime, time or the reason it waits. |
| `src/pages/mod.rs` | `Mode` (`Main`, `Board`, `List`) is part of `Page::Overview` and `Page::Project`, so back and forward move between views too. |

## Title bar

The window has no title bar of the system's. The sidebar's head and the bar above the page take its place in the
theme's colors: their empty parts move the window, a double click zooms it. On macOS the system's traffic lights sit in
them, and `--tl-inset` is the room they need (0 in full screen). On Linux and Windows the app draws minimize, maximize
and close at the end of the bar (`html.csd`). Whatever goes into the bar and takes a click needs
`app-region: no-drag`; `shell.css` says so for buttons and segmented controls.

## Views

The overview and every project show the same work in three ways, chosen by a control in the header or with ⌘1, ⌘2,
⌘3. On a phone the control has a row of its own under the bar. The last view of the overview and of each project is
kept on this machine; the sidebar and the palette open that one (`Intent::Visit`). A link that needs a certain view,
such as a notification about a card, names it.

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
| Task | Title, state, facts, actions (cancel, retry, priority, project, member), the card when blocked, body, live transcript while it runs, runs so far, thread with a composer. |
| Project settings | Name, goal, color, repositories, checks, folders per machine, member, runtimes, parallel limit, own rest hours, webhooks, archive, delete. |
| Automation | Routines, GitHub webhook, generic hooks, deliveries with outcome and replay. |
| Reports | Files under `reports/`, rendered. |
| Hosts | Machines: load, runtimes with ACP version, accounts, running tasks, how to add one. |
| Settings | General, members, runtimes, accounts and secrets, rest hours, notifications, safety. |
| Login | Email, then the code. |

## Rules

- Texts are in Chinese and English and live in `src/text.rs`, in the section of the page's own name; no wording in
  page code. A `Text` without both does not build. The language is `settings.owner.language`; before the settings
  arrive it is the last one, else the system's. A change builds the shell and the page again, so what has to survive
  it lives in the shell, the store or the document's memory, not in a view.
- Styles of a page live in its own file under `src/styles/`. Theme variables only.
- A form saves as a whole with one accent button, shows what is wrong next to the field, and keeps what was typed when
  another machine changes the data meanwhile. A switch saves at once.
- Every state has a picture: loading, empty, error, long texts, narrow window. Scripts are in `goldens/<area>.txt`.
- Nothing is lost silently: deleting a project or a hook asks first and names what goes.
