# Third-party notices

Niuma is licensed under the [GNU AGPL v3.0](LICENSE). Parts of it are ported from the projects below. All three are
under the MIT License, whose text is at the end.

## Noop

<https://github.com/huacnlee/noop> · Copyright (c) 2026 Jason Lee

| Noop | Niuma |
|---|---|
| `backend/cloud/src/{index,files,budget,uploads,smtp,secrets,authcode}.ts` | `cloud/src/{core,index,auth,files,budget,media,smtp,secrets}.ts` |
| `backend/src/{core,cli,decisions,autonomy,brain,waits}.ts` | `crates/niuma-core/src/{autonomy,schedule}.rs`, `crates/niumad/src/{tasks,decisions,queue,routines,brain,judge}.rs` |
| `backend/cloud/src/tools.ts`, `backend/src/server.ts` | `crates/niumad/src/{brain,inbox}.rs` |
| `backend/src/{sync,integrity}.ts` | `crates/niumad/src/sync.rs` |
| `backend/src/{accounts,resources}.ts` | `crates/niumad/src/{accounts,resources}.rs` |
| `backend/src/{runner,workspaces}.ts` | `crates/niumad/src/run/` |
| `backend/templates`, `backend/presets` | `templates/` |

## Tern

<https://github.com/zerx-lab/tern> · Copyright (c) 2026 Stencil Labs, Inc.

| Tern | Niuma |
|---|---|
| `lib/acp/src/{catalog,launch,install}.rs` | `crates/niuma-acp/src/{catalog,install}.rs` |
| `app/tern/src/github/` | `crates/niuma-github/src/github/` |
| `app/tern/src/view/github/`, `app/tern/src/session/github.rs` | `crates/niuma-github/src/{view/,block.rs}` |
| `app/tern/src/view/diff/{mod,model,rows}.rs` | `crates/niuma-github/src/diff/` |
| `app/tern/src/view/{menus,keymap}.rs`, `app/tern/src/view/git/{avatar,fmt}.rs` | `crates/niuma-github/src/{menus,avatar}.rs`, `crates/niuma-github/src/view/fmt.rs` |
| `lib/notebook/src/ansi.rs` | `crates/niuma-github/src/view/run/ansi.rs` |
| `app/tern/styles/{github*,diff-rows}.css`, `app/tern/locales/`, `app/tern/goldens/fixtures/github/` | `crates/niuma-github/{styles,locales,fixtures}/` |

## roboomp

<https://github.com/stencil-hq/roboomp> · Copyright (c) 2026 Stencil Labs, Inc.

| roboomp | Niuma |
|---|---|
| `src/robomp/{github_events,host_tools,notes}.py` | `crates/niumad/src/github/` |
| `src/robomp/prompts` | `templates/agents/{triager,reviewer}/profile.md` |

## MIT License

Permission is hereby granted, free of charge, to any person obtaining a copy of this software and associated
documentation files (the "Software"), to deal in the Software without restriction, including without limitation the
rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and to permit
persons to whom the Software is furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all copies or substantial portions of the
Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE
WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR
COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR
OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
