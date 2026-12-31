//! The runtimes Niuma knows, where their programs are on this machine and how
//! each one is started. Ported from Tern's `lib/acp/src/{catalog,launch}.rs`.
//!
//! Launch commands and adapter versions are those of the official ACP registry
//! (<https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json>,
//! read 2026-12-30). The rest names its source where it is used.

use std::{
    env,
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
};

use serde_json::{Value, json};

use crate::install;

/// A program to run, with its arguments and the environment added on top of the
/// daemon's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Launch {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

/// A runtime Niuma knows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Runtime {
    pub id: &'static str,
    pub name: &'static str,
    pub how: How,
    /// The variable that moves the runtime's sign-in and settings to another
    /// folder, one per account; none when it keeps one sign-in per user.
    pub account_env: Option<&'static str>,
    /// The command that signs an account in, run in a terminal.
    pub login: Option<&'static [&'static str]>,
    /// What a model setting of this runtime looks like; empty when the only way
    /// to know is to ask a session for its models.
    pub model_hint: &'static str,
    /// Environment the runtime always runs with.
    pub env: &'static [(&'static str, &'static str)],
    /// Values of the `mode` option to choose for an unattended session, best
    /// first. See [`unattended_mode`].
    unattended: &'static [&'static str],
}

/// How a runtime comes to speak ACP on stdio.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum How {
    /// Its own CLI does, given `args`.
    Native {
        program: &'static str,
        args: &'static [&'static str],
    },
    /// An npm adapter does, installed on first use.
    Adapter {
        package: &'static str,
        version: &'static str,
        /// The command the package installs.
        bin: &'static str,
        /// The runtime's CLI, which the adapter drives.
        cli: &'static str,
        /// The variable that tells the adapter where that CLI is.
        cli_env: &'static str,
    },
}

/// The first one installed is what works when the owner set no order.
pub const RUNTIMES: &[Runtime] = &[
    // `omp acp --help` and omp's `approval-mode.md` (19.9.0): `write` approves
    // reads and writes and asks for `bash` and `eval`; ACP has no session field
    // for it, only this flag. PI_CODING_AGENT_DIR: `omp --help`.
    Runtime {
        id: "omp",
        name: "Oh My Pi",
        how: How::Native {
            program: "omp",
            args: &["acp", "--approval-mode", "write"],
        },
        account_env: Some("PI_CODING_AGENT_DIR"),
        login: Some(&["omp", "login"]),
        model_hint: "openai/gpt-5.2",
        env: &[],
        unattended: &[],
    },
    // CLAUDE_CODE_EXECUTABLE (which needs Claude Code 2.1.327 or newer):
    // the adapter's README. CLAUDE_CONFIG_DIR and `claude auth login`:
    // <https://code.claude.com/docs/en/env-vars> and `.../cli-reference`.
    Runtime {
        id: "claude",
        name: "Claude Code",
        how: How::Adapter {
            package: "@agentclientprotocol/claude-agent-acp",
            version: "0.120.1",
            bin: "claude-agent-acp",
            cli: "claude",
            cli_env: "CLAUDE_CODE_EXECUTABLE",
        },
        account_env: Some("CLAUDE_CONFIG_DIR"),
        login: Some(&["claude", "auth", "login"]),
        model_hint: "opus",
        env: &[],
        // `dist/session-mode.js` of the adapter: option `mode`. Without a
        // choice a session starts in `auto`, which runs commands unasked.
        unattended: &["acceptEdits", "default"],
    },
    // CODEX_PATH (which needs Codex 0.166.0 or newer, `minimumCodexVersion`)
    // and CODEX_HOME: the adapter's README and package.json.
    Runtime {
        id: "codex",
        name: "Codex",
        how: How::Adapter {
            package: "@agentclientprotocol/codex-acp",
            version: "2.18.0",
            bin: "codex-acp",
            cli: "codex",
            cli_env: "CODEX_PATH",
        },
        account_env: Some("CODEX_HOME"),
        login: Some(&["codex", "login"]),
        model_hint: "",
        env: &[],
        // `AgentMode` in the adapter's `dist/index.js`. `workspace-write` edits
        // the workspace and runs commands in Codex's sandbox, asking for those
        // that need the network or write outside it. No mode asks for every
        // command. The default, `agent`, has a model answer the requests.
        unattended: &["workspace-write", "read-only"],
    },
    // GEMINI_CLI_HOME: the CLI's `docs/reference/configuration.md`. Mode ids:
    // `ApprovalMode` in its bundle. Signing in is part of its own interface.
    Runtime {
        id: "gemini",
        name: "Gemini CLI",
        how: How::Native {
            program: "gemini",
            args: &["--acp"],
        },
        account_env: Some("GEMINI_CLI_HOME"),
        login: None,
        model_hint: "",
        env: &[],
        unattended: &["autoEdit", "default"],
    },
    // OpenCode allows everything unless told otherwise
    // (<https://opencode.ai/v2/docs/permissions>). `opencode acp` starts its
    // own server, which reads OPENCODE_CONFIG_CONTENT over the user's and the
    // project's settings (`packages/core/src/config.ts`, v2.7.0); the singular
    // `permission` form is understood by version 1 and 2 alike. Its `mode`
    // option picks an agent, not what is allowed.
    Runtime {
        id: "opencode",
        name: "OpenCode",
        how: How::Native {
            program: "opencode",
            args: &["acp"],
        },
        account_env: None,
        login: Some(&["opencode", "auth", "login"]),
        model_hint: "provider/model",
        env: &[(
            "OPENCODE_CONFIG_CONTENT",
            r#"{"permission":{"bash":"ask"}}"#,
        )],
        unattended: &[],
    },
    // `--allow-tool=write`, COPILOT_HOME and `copilot login`: GitHub's Copilot
    // CLI reference. Mode ids are URLs, as verified on 1.0.113 by
    // <https://github.com/agentproto/ts/tree/main/adapters/copilot-cli>.
    Runtime {
        id: "copilot",
        name: "GitHub Copilot",
        how: How::Native {
            program: "copilot",
            args: &["--acp", "--allow-tool=write"],
        },
        account_env: Some("COPILOT_HOME"),
        login: Some(&["copilot", "login"]),
        model_hint: "",
        env: &[],
        unattended: &[
            "https://agentclientprotocol.com/protocol/session-modes#agent",
            "agent",
        ],
    },
    // QWEN_HOME and the mode ids: the 0.35.0 package's bundle, whose `auth`
    // subcommand says it was removed.
    Runtime {
        id: "qwen",
        name: "Qwen Code",
        how: How::Native {
            program: "qwen",
            args: &["--acp"],
        },
        account_env: Some("QWEN_HOME"),
        login: None,
        model_hint: "",
        env: &[],
        unattended: &["auto-edit", "default"],
    },
    // KIMI_CODE_HOME, `kimi login` and `ACP_MODES`: `dist/main.mjs` of
    // `@moonshot-ai/kimi-code` 2.11.1. `default` asks for edits too; its `auto`
    // asks for nothing.
    Runtime {
        id: "kimi",
        name: "Kimi Code",
        how: How::Native {
            program: "kimi",
            args: &["acp"],
        },
        account_env: Some("KIMI_CODE_HOME"),
        login: Some(&["kimi", "login"]),
        model_hint: "",
        env: &[],
        unattended: &["default"],
    },
    // Modes, GOOSE_PATH_ROOT and `goose configure`:
    // <https://goose-docs.ai/docs/guides/environment-variables> and
    // `.../goose-cli-commands`. It starts in `auto`, which asks for nothing;
    // only `approve` is sure to ask before a command.
    Runtime {
        id: "goose",
        name: "goose",
        how: How::Native {
            program: "goose",
            args: &["acp"],
        },
        account_env: Some("GOOSE_PATH_ROOT"),
        login: Some(&["goose", "configure"]),
        model_hint: "",
        env: &[],
        unattended: &["approve"],
    },
    // <https://cursor.com/docs/cli/acp> and `.../reference/authentication`.
    // CURSOR_CONFIG_DIR moves settings but not the sign-in, so no accounts.
    Runtime {
        id: "cursor",
        name: "Cursor",
        how: How::Native {
            program: "cursor-agent",
            args: &["acp"],
        },
        account_env: None,
        login: Some(&["cursor-agent", "login"]),
        model_hint: "",
        env: &[],
        unattended: &["agent"],
    },
    // mistral-vibe v3.2.8: `vibe/acp/agent.py` (`--setup` is its sign-in),
    // `vibe/core/agents/models.py`, `vibe/core/paths/_vibe_home.py`.
    Runtime {
        id: "vibe",
        name: "Mistral Vibe",
        how: How::Native {
            program: "vibe-acp",
            args: &[],
        },
        account_env: Some("VIBE_HOME"),
        login: Some(&["vibe-acp", "--setup"]),
        model_hint: "",
        env: &[],
        unattended: &["accept-edits", "ask"],
    },
    // The adapter's README (AMP_CLI_PATH, `amp login`). Its `default` mode
    // leaves permissions to Amp, which asks for nothing unless the owner set
    // permission rules; the other mode, `bypass`, is never chosen.
    Runtime {
        id: "amp",
        name: "Amp",
        how: How::Adapter {
            package: "amp-acp",
            version: "0.15.0",
            bin: "amp-acp",
            cli: "amp",
            cli_env: "AMP_CLI_PATH",
        },
        account_env: None,
        login: Some(&["amp", "login"]),
        model_hint: "",
        env: &[],
        unattended: &["default"],
    },
];

/// The built-in runtime `id`.
pub fn runtime(id: &str) -> Option<&'static Runtime> {
    RUNTIMES.iter().find(|runtime| runtime.id == id)
}

/// Why a runtime cannot be started. The text tells the owner what to do.
#[derive(Debug, thiserror::Error)]
pub enum LaunchError {
    #[error("{name} cannot start: install it so that `{program}` is on PATH")]
    Missing { name: String, program: String },
    #[error("{package} needs Node.js with npm, or Bun: install one of them")]
    NoRunner { package: String },
    #[error("the runtime's command is empty")]
    EmptyCommand,
    #[error("installing {package} failed: {output}")]
    Install { package: String, output: String },
    #[error("installing {package} left no `{bin}` command")]
    NoBin { package: String, bin: String },
    #[error("cannot prepare the runtime: {0}")]
    Io(#[from] io::Error),
}

/// The folders programs are looked for in: `PATH`, then the folders installers
/// use that a launchd or systemd service does not have on its `PATH`.
fn search_folders() -> Vec<PathBuf> {
    let mut folders: Vec<PathBuf> = env::var_os("PATH")
        .map(|path| env::split_paths(&path).collect())
        .unwrap_or_default();
    let home = env::var_os("HOME").map(PathBuf::from);
    if let Some(home) = &home {
        folders.extend([".local/bin", ".bun/bin", ".cargo/bin"].map(|folder| home.join(folder)));
    }
    folders.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
    if let Some(home) = &home {
        // fnm and nvm put node on PATH from the shell's profile only.
        let fnm = env::var_os("FNM_DIR").map(PathBuf::from);
        let fnm = fnm.into_iter().chain(
            [
                ".local/share/fnm",
                "Library/Application Support/fnm",
                ".fnm",
            ]
            .map(|folder| home.join(folder)),
        );
        folders.extend(
            fnm.map(|folder| folder.join("aliases/default/bin"))
                .find(|folder| folder.is_dir()),
        );
        let nvm = env::var_os("NVM_DIR").map_or_else(|| home.join(".nvm"), PathBuf::from);
        folders.extend(nvm_default(&nvm));
    }
    // A relative entry would mean something else in every working folder.
    let mut kept: Vec<PathBuf> = Vec::with_capacity(folders.len());
    for folder in folders {
        if folder.is_absolute() && !kept.contains(&folder) {
            kept.push(folder);
        }
    }
    kept
}

/// The `bin` of the node version nvm's `default` alias stands for.
fn nvm_default(nvm: &Path) -> Option<PathBuf> {
    let alias = |name: &str| fs::read_to_string(nvm.join("alias").join(name)).ok();
    let mut wanted = alias("default")?.trim().to_owned();
    // An alias may name another one: `lts/*`, then `lts/jod`, then `v22`.
    for _ in 0..4 {
        match alias(&wanted) {
            Some(next) => next.trim().clone_into(&mut wanted),
            None => break,
        }
    }
    let numbers = |version: &str| -> Option<Vec<u64>> {
        version
            .trim_start_matches('v')
            .split('.')
            .map(|number| number.parse().ok())
            .collect()
    };
    let wanted = match wanted.as_str() {
        "node" | "stable" => Vec::new(),
        version => numbers(version)?,
    };
    fs::read_dir(nvm.join("versions/node"))
        .ok()?
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let version = numbers(entry.file_name().to_str()?)?;
            version
                .starts_with(&wanted)
                .then(|| (version, entry.path().join("bin")))
        })
        .max()
        .map(|(_, bin)| bin)
}

/// Where `program` is: itself when it is an absolute path to an executable,
/// else the first one of that name in `PATH` and the usual user folders.
pub fn locate(program: &str) -> Option<PathBuf> {
    locate_in(program, &search_folders())
}

pub(crate) fn locate_in(program: &str, folders: &[PathBuf]) -> Option<PathBuf> {
    let path = Path::new(program);
    if path.is_absolute() {
        return executable(path).then(|| path.to_path_buf());
    }
    folders
        .iter()
        .map(|folder| folder.join(path))
        .find(|candidate| executable(candidate))
}

fn executable(path: &Path) -> bool {
    let Ok(metadata) = fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        metadata.is_file()
    }
}

/// The `PATH` to give child processes: what [`locate`] searches, so that a
/// runtime started by a service finds `node`, `git` and the rest.
pub fn service_path() -> OsString {
    join_path(&search_folders())
}

pub(crate) fn join_path(folders: &[PathBuf]) -> OsString {
    // A folder with the separator in its name cannot be written into PATH.
    env::join_paths(
        folders
            .iter()
            .filter(|folder| env::join_paths([folder]).is_ok()),
    )
    .unwrap_or_default()
}

/// Whether `runtime` can be started on this machine: none when it cannot, else
/// the version of the adapter Niuma runs for it, empty for a native one.
pub fn installed(runtime: &Runtime) -> Option<String> {
    installed_in(runtime, &search_folders())
}

fn installed_in(runtime: &Runtime, folders: &[PathBuf]) -> Option<String> {
    match runtime.how {
        How::Native { program, .. } => locate_in(program, folders).map(|_| String::new()),
        How::Adapter { version, cli, .. } => {
            locate_in(cli, folders)?;
            node(folders)?;
            Some(version.to_owned())
        }
    }
}

/// What runs an adapter.
fn node(folders: &[PathBuf]) -> Option<PathBuf> {
    locate_in("node", folders).or_else(|| locate_in("bun", folders))
}

/// How to start `runtime`: the owner's `custom` command (program and
/// arguments) when there is one, else the built-in way. An adapter that is not
/// under `tools/<id>` at its pinned version is installed there first.
pub async fn launch(
    runtime: &Runtime,
    custom: Option<&[String]>,
    tools: &Path,
) -> Result<Launch, LaunchError> {
    launch_in(runtime, custom, tools, &search_folders()).await
}

/// How to start a runtime of the owner's own, which [`RUNTIMES`] does not have.
pub fn custom_launch(name: &str, command: &[String]) -> Result<Launch, LaunchError> {
    custom_in(name, command, &search_folders())
}

fn custom_in(name: &str, command: &[String], folders: &[PathBuf]) -> Result<Launch, LaunchError> {
    let (program, args) = command.split_first().ok_or(LaunchError::EmptyCommand)?;
    Ok(Launch {
        program: require(name, program, folders)?,
        args: args.to_vec(),
        env: Vec::new(),
    })
}

fn require(name: &str, program: &str, folders: &[PathBuf]) -> Result<PathBuf, LaunchError> {
    locate_in(program, folders).ok_or_else(|| LaunchError::Missing {
        name: name.to_owned(),
        program: program.to_owned(),
    })
}

async fn launch_in(
    runtime: &Runtime,
    custom: Option<&[String]>,
    tools: &Path,
    folders: &[PathBuf],
) -> Result<Launch, LaunchError> {
    let env = runtime
        .env
        .iter()
        .map(|&(key, value)| (key.to_owned(), value.to_owned()));
    if let Some(command) = custom {
        let mut launch = custom_in(runtime.name, command, folders)?;
        launch.env.extend(env);
        return Ok(launch);
    }
    match runtime.how {
        How::Native { program, args } => Ok(Launch {
            program: require(runtime.name, program, folders)?,
            args: args.iter().map(|&arg| arg.to_owned()).collect(),
            env: env.collect(),
        }),
        How::Adapter {
            package,
            version,
            bin,
            cli,
            cli_env,
        } => {
            let cli = require(runtime.name, cli, folders)?;
            let spec = format!("{package}@{version}");
            let node = node(folders).ok_or_else(|| LaunchError::NoRunner {
                package: spec.clone(),
            })?;
            let script = install::ensure(
                &tools.join(runtime.id),
                package,
                version,
                bin,
                |folder| async move { install::package_manager(&folder, &spec, folders).await },
            )
            .await?;
            let cli = (cli_env.to_owned(), cli.to_string_lossy().into_owned());
            Ok(Launch {
                program: node,
                args: vec![script.to_string_lossy().into_owned()],
                env: env.chain([cli]).collect(),
            })
        }
    }
}

/// The command that signs an account of `runtime` in. Run it in a terminal
/// with the account's [`Runtime::account_env`] set.
pub fn login_command(runtime: &Runtime) -> Option<Vec<String>> {
    runtime
        .login
        .map(|command| command.iter().map(|&word| word.to_owned()).collect())
}

/// The `_meta` of `session/new`, and of every `session/resume` of that session,
/// which an unattended session of `runtime_id` needs.
///
/// Claude Code takes `_meta.claudeCode.options` as SDK options
/// (`dist/new-session-meta.d.ts` of the adapter; `dist/v1/acp-agent.js` and
/// `dist/v2/agent.js` spread them into the query). Its `settings` are a layer
/// over the user's and the project's, and an `ask` rule wins over their `allow`
/// rules and over the permission mode, so every command reaches the gates,
/// those a sandbox would run unasked included
/// (<https://code.claude.com/docs/en/agent-sdk/permissions>).
/// `allowDangerouslySkipPermissions: false` takes `bypassPermissions` away.
pub fn session_meta(runtime_id: &str) -> Option<Value> {
    (runtime_id == "claude").then(|| {
        json!({
            "claudeCode": {
                "options": {
                    "allowDangerouslySkipPermissions": false,
                    "settings": {
                        "permissions": { "ask": ["Bash"] },
                        "sandbox": { "autoAllowBashIfSandboxed": false },
                    },
                },
            },
        })
    })
}

/// The session option category and its preferred values, best first, for a
/// session nobody watches: edits in the workspace go through and commands still
/// raise a permission request, as far as the runtime can do that. None when it
/// is decided at launch instead. A runtime may have several options of the
/// category: take the one that offers one of the values.
pub fn unattended_mode(runtime_id: &str) -> Option<(&'static str, &'static [&'static str])> {
    let values = runtime(runtime_id)?.unattended;
    (!values.is_empty()).then_some(("mode", values))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::install::testing::Folder;

    #[test]
    fn locate_takes_the_first_executable_in_folder_order() {
        let root = Folder::new();
        let plain = root.file("a/tool");
        let second = root.program("b/tool");
        root.program("c/tool");
        let folders = [
            root.path().join("a"),
            root.path().join("b"),
            root.path().join("c"),
        ];
        assert_eq!(locate_in("tool", &folders), Some(second));
        assert_eq!(locate_in("other", &folders), None);
        assert_eq!(locate_in("", &folders), None);
        assert_eq!(locate_in(plain.to_str().unwrap(), &folders), None);
        let direct = root.program("elsewhere/tool");
        assert_eq!(locate_in(direct.to_str().unwrap(), &[]), Some(direct));
    }

    #[test]
    fn nvm_default_follows_aliases_to_the_newest_matching_version() {
        let root = Folder::new();
        for version in ["v20.11.0", "v22.3.0", "v22.10.0", "v24.1.0"] {
            root.file(&format!("versions/node/{version}/bin/node"));
        }
        root.write("alias/default", "lts/*\n");
        root.write("alias/lts/*", "lts/jod\n");
        root.write("alias/lts/jod", "v22\n");
        assert_eq!(
            nvm_default(root.path()),
            Some(root.path().join("versions/node/v22.10.0/bin"))
        );
        root.write("alias/default", "node\n");
        assert_eq!(
            nvm_default(root.path()),
            Some(root.path().join("versions/node/v24.1.0/bin"))
        );
    }

    #[tokio::test]
    async fn a_native_runtime_starts_its_located_cli() {
        let root = Folder::new();
        let omp = runtime("omp").unwrap();
        let folders = [root.path().join("bin")];
        let missing = launch_in(omp, None, root.path(), &folders).await;
        assert!(matches!(
            missing,
            Err(LaunchError::Missing { program, .. }) if program == "omp"
        ));
        assert_eq!(installed_in(omp, &folders), None);
        let program = root.program("bin/omp");
        let launch = launch_in(omp, None, root.path(), &folders).await.unwrap();
        assert_eq!(launch.program, program);
        assert_eq!(launch.args, ["acp", "--approval-mode", "write"]);
        assert_eq!(installed_in(omp, &folders), Some(String::new()));
    }

    #[tokio::test]
    async fn a_custom_command_replaces_the_program_and_keeps_the_environment() {
        let root = Folder::new();
        let wrapper = root.program("bin/wrapper");
        let folders = [root.path().join("bin")];
        let opencode = runtime("opencode").unwrap();
        let command = ["wrapper".to_owned(), "--stdio".to_owned()];
        let launch = launch_in(opencode, Some(&command), root.path(), &folders)
            .await
            .unwrap();
        assert_eq!(launch.program, wrapper);
        assert_eq!(launch.args, ["--stdio"]);
        // Without it OpenCode would run every command unasked.
        assert_eq!(launch.env[0].0, "OPENCODE_CONFIG_CONTENT");

        let empty = launch_in(opencode, Some(&[]), root.path(), &folders).await;
        assert!(matches!(empty, Err(LaunchError::EmptyCommand)));
        let absent = ["absent".to_owned()];
        let missing = launch_in(opencode, Some(&absent), root.path(), &folders).await;
        assert!(matches!(missing, Err(LaunchError::Missing { .. })));
    }

    #[tokio::test]
    async fn an_installed_adapter_is_run_by_node_and_told_where_the_cli_is() {
        let root = Folder::new();
        let folders = [root.path().join("bin")];
        let claude = runtime("claude").unwrap();
        let cli = root.program("bin/claude");
        let without_node = launch_in(claude, None, root.path(), &folders).await;
        assert!(matches!(without_node, Err(LaunchError::NoRunner { .. })));
        let node = root.program("bin/node");
        let script = root.program("tools/claude/node_modules/.bin/claude-agent-acp");
        let How::Adapter {
            package, version, ..
        } = claude.how
        else {
            panic!("claude is run through an adapter");
        };
        root.write(
            "tools/claude/installed.json",
            &format!(r#"{{"package":"{package}","version":"{version}"}}"#),
        );
        let launch = launch_in(claude, None, &root.path().join("tools"), &folders)
            .await
            .unwrap();
        assert_eq!(launch.program, node);
        assert_eq!(launch.args, [script.to_str().unwrap()]);
        assert_eq!(
            launch.env,
            [(
                "CLAUDE_CODE_EXECUTABLE".to_owned(),
                cli.to_str().unwrap().to_owned()
            )]
        );
    }
}
