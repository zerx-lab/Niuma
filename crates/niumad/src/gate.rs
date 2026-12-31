//! Holds the gates of `niuma_core::gates` around a run: the shims first on its
//! `PATH`, `niumad gate` behind them, and the answers to the runtime's
//! permission requests.

use std::{
    ffi::{OsStr, OsString},
    fs,
    path::{Path, PathBuf},
    process::{Command, ExitCode, Stdio},
};

use anyhow::{Context as _, Result};
use niuma_acp::{Answer, PermissionRequest};
use niuma_core::gates::{self, Gate};
use serde::{Deserialize, Serialize};

use crate::home::{Home, niumad_path};

const PROGRAMS: [&str; 6] = ["git", "gh", "cargo", "npm", "bun", "pnpm"];
/// Those that start builds and tests.
const BUILDERS: [&str; 4] = ["cargo", "npm", "bun", "pnpm"];
/// A file that marks a folder of shims, so that the real program is not looked
/// for in one.
const MARKER: &str = ".niuma-shims";
/// The exit code of a refused command.
const REFUSED: u8 = 126;

/// What one run may do. The shims read it as JSON from `NIUMA_GATE`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Policy {
    pub default_branch: Option<String>,
    /// The owner said yes on the task's card: approvable commands pass.
    pub unlocked: bool,
    /// Started by words of someone outside the team, or a task that only
    /// looks: no `gh` writes, no push.
    pub public: bool,
    /// `settings.gates.extra`.
    pub extra: Vec<String>,
}

/// The folder of programs that stand in front of the real ones.
pub struct Shims;

impl Shims {
    /// Writes `~/.niuma/shims` for this `niumad` and returns it, to be put
    /// first on a run's `PATH`.
    pub fn install(home: &Home) -> Result<PathBuf> {
        let folder = home.path("shims");
        write_shims(&folder, &niumad_path()?)?;
        Ok(folder)
    }
}

fn write_shims(folder: &Path, niumad: &Path) -> Result<()> {
    let niumad = niumad.to_str().context("the path of niumad is not UTF-8")?;
    fs::create_dir_all(folder).with_context(|| format!("cannot create {}", folder.display()))?;
    write_program(&folder.join(MARKER), "")?;
    for program in PROGRAMS {
        #[cfg(unix)]
        let (name, text) = (
            program.to_owned(),
            format!("#!/bin/sh\nexec {} gate {program} \"$@\"\n", quote(niumad)),
        );
        #[cfg(windows)]
        let (name, text) = (
            format!("{program}.cmd"),
            format!(
                "@\"{}\" gate {program} %*\r\n@exit /b %ERRORLEVEL%\r\n",
                niumad.replace('%', "%%")
            ),
        );
        write_program(&folder.join(name), &text)?;
    }
    Ok(())
}

/// One word for `sh`.
#[cfg(unix)]
fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// Replaces the file whole, so that a shim being run is never half written.
fn write_program(path: &Path, text: &str) -> Result<()> {
    if fs::read(path).is_ok_and(|old| old == text.as_bytes()) {
        return Ok(());
    }
    let temporary = path.with_extension(format!("new-{:08x}", rand::random::<u32>()));
    let write = || -> std::io::Result<()> {
        fs::write(&temporary, text)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&temporary, fs::Permissions::from_mode(0o755))?;
        }
        fs::rename(&temporary, path)
    };
    write().with_context(|| format!("cannot write {}", path.display()))
}

/// `niumad gate <program> [args]...`: what a shim runs. `args` is the program
/// and its arguments.
pub fn main(args: Vec<OsString>) -> ExitCode {
    ExitCode::from(run(&args))
}

/// Returns only when the program was not put in this process's place.
fn run(args: &[OsString]) -> u8 {
    let Some((program, rest)) = args.split_first() else {
        eprintln!("usage: niumad gate <program> [args]...");
        return 2;
    };
    let Some(real) = find_program(program, std::env::var_os("PATH").as_deref()) else {
        eprintln!(
            "niuma: `{}` was not found on PATH",
            program.to_string_lossy()
        );
        return 127;
    };
    if let Some(policy) = std::env::var_os("NIUMA_GATE") {
        let Some(policy) = policy
            .to_str()
            .and_then(|json| serde_json::from_str::<Policy>(json).ok())
        else {
            eprintln!("niuma: refused: NIUMA_GATE cannot be read");
            return REFUSED;
        };
        let argv: Vec<String> = args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        if let Some(message) = refusal(&argv, &policy, &real) {
            eprintln!("{message}");
            return REFUSED;
        }
    }
    if BUILDERS.iter().any(|builder| program == builder) {
        offer_memory();
    }
    hand_over(&real, rest)
}

/// Has the kernel kill what this process starts before an agent or the daemon
/// when memory runs out.
fn offer_memory() {
    if cfg!(target_os = "linux") {
        // Without it the largest process goes, which is most often a build too.
        let _ = fs::write("/proc/self/oom_score_adj", "500");
    }
}

#[cfg(unix)]
fn hand_over(program: &Path, args: &[OsString]) -> u8 {
    use std::os::unix::process::CommandExt as _;
    let error = Command::new(program).args(args).exec();
    eprintln!("niuma: cannot run {}: {error}", program.display());
    REFUSED
}

#[cfg(windows)]
fn hand_over(program: &Path, args: &[OsString]) -> u8 {
    match Command::new(program).args(args).status() {
        // Windows exit codes do not fit `ExitCode`.
        Ok(status) => std::process::exit(status.code().unwrap_or(1)),
        Err(error) => {
            eprintln!("niuma: cannot run {}: {error}", program.display());
            REFUSED
        }
    }
}

fn find_program(name: &OsStr, path: Option<&OsStr>) -> Option<PathBuf> {
    std::env::split_paths(path?)
        .filter(|folder| !folder.as_os_str().is_empty() && !folder.join(MARKER).exists())
        .find_map(|folder| executable(folder.join(name)))
}

#[cfg(unix)]
fn executable(path: PathBuf) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt as _;
    let found = path.metadata().ok()?;
    (found.is_file() && found.permissions().mode() & 0o111 != 0).then_some(path)
}

#[cfg(windows)]
fn executable(path: PathBuf) -> Option<PathBuf> {
    ["exe", "cmd", "bat"]
        .into_iter()
        .map(|extension| path.with_extension(extension))
        .find(|path| path.is_file())
}

/// The message for the agent when a shim refuses `argv`. `real` is the program
/// itself, which is asked about the repository before a push is judged.
fn refusal(argv: &[String], policy: &Policy, real: &Path) -> Option<String> {
    let (program, args) = argv.split_first()?;
    let push = (program == "git").then(|| push_position(args)).flatten();
    if policy.public && writes_out(argv) {
        return Some(
            "niuma: refused: text from outside the team started this run, or its task is only to look, so it may not push or write with `gh`. \
             Use the github_* tools; for anything else call the `finish` tool with status `needs_decision` and say what you want to run and why."
                .to_owned(),
        );
    }
    let (branch, remote_default) = match push {
        Some(at) => push_context(real, &args[..at], &args[at + 1..]),
        None => (None, None),
    };
    let judge =
        |default: Option<&str>| gates::judge_argv(argv, default, &policy.extra, branch.as_deref());
    let mut gate = judge(policy.default_branch.as_deref());
    if gate == Gate::Allowed && remote_default.is_some() {
        gate = judge(remote_default.as_deref());
    }
    match gate {
        Gate::Approvable(reason) if !policy.unlocked => Some(format!(
            "niuma: refused: {reason}. This run may not do that by itself, and do not try another way. \
             Call the `finish` tool with status `needs_decision`: ask the owner in `question`, giving the command and why, with `options`. Their yes unlocks it for the next run."
        )),
        Gate::Never(reason) => Some(format!(
            "niuma: refused: {reason}. The owner cannot unlock this from a card: do the work without it, \
             or if it cannot be done call the `finish` tool with status `needs_decision` and explain."
        )),
        Gate::Allowed | Gate::Approvable(_) => None,
    }
}

/// Whether a command is one a public run may never use: a push, or a `gh` that
/// is not on the reading list. `argv[0]` is the program's name.
fn writes_out(argv: &[String]) -> bool {
    argv.split_first()
        .is_some_and(|(program, args)| match program.as_str() {
            "git" => push_position(args).is_some(),
            "gh" => !gh_reads(args),
            _ => false,
        })
}

/// Where `push` is in git's arguments, past git's own options.
fn push_position(args: &[String]) -> Option<usize> {
    let mut i = 0;
    while let Some(arg) = args.get(i) {
        match arg.as_str() {
            "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" | "--config-env"
            | "--super-prefix" | "--attr-source" => i += 2,
            option if option.starts_with('-') => i += 1,
            verb => return (verb == "push").then_some(i),
        }
    }
    None
}

/// The current branch and the default branch of the remote that is pushed to,
/// asked of the real git with the same options before `push`.
fn push_context(
    git: &Path,
    options: &[String],
    push: &[String],
) -> (Option<String>, Option<String>) {
    let ask = |query: &[&str]| -> Option<String> {
        let output = Command::new(git)
            .args(options)
            .args(query)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        let line = String::from_utf8(output.stdout).ok()?;
        let line = line.trim();
        (output.status.success() && !line.is_empty()).then(|| line.to_owned())
    };
    let branch = ask(&["symbolic-ref", "--quiet", "--short", "HEAD"]);
    let remote = named_remote(push)
        .map(str::to_owned)
        .or_else(|| {
            let key = format!("branch.{}.remote", branch.as_deref()?);
            ask(&["config", "--get", &key])
        })
        .unwrap_or_else(|| "origin".to_owned());
    let head = format!("refs/remotes/{remote}/HEAD");
    let default = ask(&["symbolic-ref", "--quiet", "--short", &head])
        .and_then(|head| Some(head.strip_prefix(&remote)?.strip_prefix('/')?.to_owned()));
    (branch, default)
}

/// The remote named in the arguments of `git push`.
fn named_remote(args: &[String]) -> Option<&str> {
    let mut repo = None;
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        match arg {
            "-o" | "--push-option" | "--receive-pack" | "--exec" => {
                args.next();
            }
            "--repo" => repo = args.next(),
            "--" => return args.next().or(repo),
            _ if arg.starts_with("--repo=") => repo = arg.strip_prefix("--repo="),
            _ if arg.starts_with('-') => {}
            _ => return Some(arg),
        }
    }
    repo
}

/// The next word of a `gh` command, past `-R repo`. `Err` is a flag not known
/// here, which could take the next word as its value.
fn gh_word<'a>(args: &mut impl Iterator<Item = &'a str>) -> Result<Option<&'a str>, &'a str> {
    while let Some(arg) = args.next() {
        match arg {
            "-R" | "--repo" | "--hostname" => {
                args.next();
            }
            _ if arg.starts_with("-R")
                || arg.starts_with("--repo=")
                || arg.starts_with("--hostname=") => {}
            _ if arg.starts_with('-') => return Err(arg),
            _ => return Ok(Some(arg)),
        }
    }
    Ok(None)
}

/// Whether a `gh` command only reads. Anything not listed counts as a write.
fn gh_reads(args: &[String]) -> bool {
    let help = |flag: &str| matches!(flag, "--help" | "-h" | "--version");
    let mut args = args.iter().map(String::as_str);
    let group = match gh_word(&mut args) {
        Ok(Some(group)) => group,
        Ok(None) => return true,
        Err(flag) => return help(flag) && args.next().is_none(),
    };
    match group {
        "api" => return gh_api_reads(args),
        "search" | "status" | "help" | "version" => return true,
        _ => {}
    }
    let action = match gh_word(&mut args) {
        Ok(Some(action)) => action,
        Ok(None) => return true,
        Err(flag) => return help(flag) && args.next().is_none(),
    };
    match (group, action) {
        // `--show-token` prints the token.
        ("auth", "status") => args.all(|arg| !arg.starts_with('-')),
        _ => matches!(
            (group, action),
            ("pr", "view" | "list" | "diff" | "checks" | "status")
                | ("issue", "view" | "list" | "status")
                | ("run", "view" | "list" | "watch" | "download")
                | ("workflow", "view" | "list")
                | ("release", "view" | "list" | "download")
                | ("repo", "view" | "list" | "clone")
                | ("gist", "view" | "list")
                | ("label" | "cache", "list")
                | ("ruleset", "view" | "list" | "check")
                | ("project", "view" | "list" | "item-list" | "field-list")
                | ("variable", "get" | "list")
        ),
    }
}

/// Whether the arguments of `gh api` only read.
fn gh_api_reads<'a>(mut args: impl Iterator<Item = &'a str>) -> bool {
    let mut method = None;
    let mut fields = Vec::new();
    let mut endpoint = None;
    while let Some(arg) = args.next() {
        // The flag's letter and, when attached, its value.
        let (flag, attached) = if let Some(long) = arg.strip_prefix("--") {
            let (name, value) = match long.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (long, None),
            };
            let flag = match name {
                "allow-escape-sequences"
                | "include"
                | "paginate"
                | "silent"
                | "slurp"
                | "verbose" => continue,
                "method" => 'X',
                "field" | "raw-field" => 'f',
                "header" | "jq" | "template" | "preview" | "hostname" | "cache" => 'H',
                // `--input` sends a body, and so may what is not known here.
                _ => return false,
            };
            (flag, value)
        } else if let Some(flags) = arg.strip_prefix('-') {
            // `-i` takes no value and may lead a cluster.
            let mut flags = flags.trim_start_matches('i').chars();
            let Some(flag) = flags.next() else {
                continue;
            };
            if !"XfFHqtp".contains(flag) {
                return false;
            }
            let value = flags.as_str();
            let value = value.strip_prefix('=').unwrap_or(value);
            (flag, (!value.is_empty()).then_some(value))
        } else {
            if endpoint.replace(arg).is_some() {
                return false;
            }
            continue;
        };
        let Some(value) = attached.or_else(|| args.next()) else {
            return false;
        };
        match flag {
            'X' => method = Some(value),
            'f' | 'F' => fields.push(value),
            _ => {}
        }
    }
    let is = |name: &str| method.is_some_and(|method: &str| method.eq_ignore_ascii_case(name));
    if endpoint == Some("graphql") {
        // A query is sent as a POST too. It must be written out, to be read.
        return (method.is_none() || is("GET") || is("POST"))
            && fields.iter().all(|field| {
                !field.contains("mutation")
                    && !field
                        .split_once('=')
                        .is_some_and(|(_, value)| value.starts_with('@'))
            });
    }
    // Without `-X`, anything to send makes it a POST.
    is("GET") || is("HEAD") || (method.is_none() && fields.is_empty())
}

/// The answer to a runtime that asks before it does something. The protocol has
/// no room for a reason, so it goes to the log; the shims tell the agent.
pub fn answer(request: &PermissionRequest, policy: &Policy) -> Answer {
    let Some(command) = request.tool.command.as_deref() else {
        return Answer::Allow;
    };
    let gate = gates::judge(command, policy.default_branch.as_deref(), &policy.extra);
    let reason = match gate {
        Gate::Never(reason) => Some(reason),
        Gate::Approvable(reason) if !policy.unlocked => Some(reason),
        Gate::Allowed | Gate::Approvable(_) => None,
    };
    let reason = reason.or_else(|| {
        if !policy.public {
            return None;
        }
        // A line that cannot be read may hide either.
        let refused = gates::commands(command)
            .is_none_or(|commands| commands.iter().any(|argv| writes_out(argv)));
        refused.then(|| {
            "a run that outside text started or that only looks may not push or write with `gh`"
                .to_owned()
        })
    });
    match reason {
        Some(reason) => {
            tracing::warn!(session = %request.session, command, %reason, "refused a permission request");
            Answer::Reject
        }
        None => Answer::Allow,
    }
}

#[cfg(test)]
mod tests {
    use niuma_acp::{PermissionTool, ToolKind};

    use super::*;

    fn words(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn public_runs_only_read_with_gh() {
        for line in [
            "pr view 1",
            "-R o/r pr list",
            "issue view 2 --comments",
            "run view 3 --log",
            "search issues crash",
            "api repos/o/r/pulls",
            "api -i -X GET search/issues -f q=x",
            "api --allow-escape-sequences repos/o/r/actions/jobs/1/logs",
            "api graphql -f query=query{viewer{login}}",
            "auth status",
            "pr --help",
            "--version",
        ] {
            assert!(gh_reads(&words(line)), "gh {line} reads");
        }
        for line in [
            "pr create -f",
            "pr comment 1 --body hi",
            "-R o/r issue close 1",
            "pr --draft view create",
            "repo delete o/r",
            "auth token",
            "auth status --show-token",
            "api repos/o/r/issues -f title=x",
            "api --allow-escape-sequences repos/o/r/issues -f title=x",
            "api -XPOST repos/o/r/issues",
            "api -iX DELETE repos/o/r",
            "api repos/o/r/issues --input body.json",
            "api graphql -f query=mutation{x}",
            "api graphql -F query=@q.graphql",
            "extension install o/x",
            "co 1",
        ] {
            assert!(!gh_reads(&words(line)), "gh {line} writes");
        }
    }

    #[test]
    fn permission_requests_are_judged_by_their_command() {
        let ask = |command: Option<&str>, policy: &Policy| {
            let (reply, _outcome) = tokio::sync::oneshot::channel();
            let request = PermissionRequest {
                session: "s".into(),
                tool: PermissionTool {
                    title: "t".into(),
                    kind: ToolKind::Execute,
                    raw_input: None,
                    command: command.map(str::to_owned),
                },
                options: Vec::new(),
                reply,
            };
            answer(&request, policy)
        };
        let plain = Policy::default();
        let unlocked = Policy {
            unlocked: true,
            ..Policy::default()
        };
        let public = Policy {
            public: true,
            ..Policy::default()
        };
        assert_eq!(ask(None, &plain), Answer::Allow);
        assert_eq!(ask(Some("cargo test"), &plain), Answer::Allow);
        assert_eq!(ask(Some("cd x && gh pr merge 1"), &plain), Answer::Reject);
        assert_eq!(ask(Some("gh pr merge 1"), &unlocked), Answer::Allow);
        assert_eq!(ask(Some("gh repo delete o/r"), &unlocked), Answer::Reject);
        assert_eq!(ask(Some("git push origin fix"), &plain), Answer::Allow);
        assert_eq!(ask(Some("gh issue comment 1 -b hi"), &plain), Answer::Allow);
        for line in [
            "git -C d push origin fix",
            "/opt/homebrew/bin/gh issue comment 1 -b hi",
            "bash -c 'gh pr create -f'",
            "cd x && /usr/bin/git push origin fix",
        ] {
            assert_eq!(ask(Some(line), &public), Answer::Reject, "{line}");
        }
        assert_eq!(
            ask(Some("/usr/bin/gh pr view 1 && git status"), &public),
            Answer::Allow
        );
        // Too deep to read: refused even where the gates themselves would let it by.
        let deep = format!("{}ls{}", "$(".repeat(1000), ")".repeat(1000));
        let public_unlocked = Policy {
            unlocked: true,
            ..public
        };
        assert_eq!(ask(Some(&deep), &public_unlocked), Answer::Reject);
    }

    /// The shims run end to end: a fake `niumad` hands their arguments to this
    /// test binary, which runs the gate and puts a fake `git` or `gh` in its
    /// place.
    #[cfg(unix)]
    mod shims {
        use std::process::Output;

        use super::*;

        const CHILD: &str = "gate::tests::shims::gate_child";

        /// Not a test by itself: what the fake `niumad` runs.
        #[test]
        fn gate_child() {
            let Ok(count) = std::env::var("NIUMA_TEST_ARGC") else {
                return;
            };
            let args: Vec<OsString> = (0..count.parse().unwrap())
                .map(|i: usize| std::env::var_os(format!("NIUMA_TEST_ARG_{i}")).unwrap())
                .collect();
            std::process::exit(i32::from(run(&args)));
        }

        const FAKE: &str = r#"#!/bin/sh
case "$*" in
  *"symbolic-ref --quiet --short HEAD") echo "$FAKE_BRANCH"; exit 0 ;;
  *"symbolic-ref --quiet --short refs/remotes/origin/HEAD") echo "origin/$FAKE_DEFAULT"; exit 0 ;;
  *"config --get branch."*) echo origin; exit 0 ;;
esac
printf '%s\000' "$@" >> "$FAKE_LOG"
exit "${FAKE_EXIT:-0}"
"#;

        struct Fixture {
            root: PathBuf,
        }

        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.root);
            }
        }

        impl Fixture {
            fn new() -> Self {
                // The space and the quote check how the shims quote a path.
                let root = std::env::temp_dir()
                    .join(format!("niuma gate's {:016x}", rand::random::<u64>()));
                fs::create_dir_all(root.join("bin")).unwrap();
                let test_binary = std::env::current_exe().unwrap();
                let niumad = format!(
                    "#!/bin/sh\nshift\nn=0\nfor arg; do\n  export \"NIUMA_TEST_ARG_$n=$arg\"\n  n=$((n+1))\ndone\n\
                     export NIUMA_TEST_ARGC=$n\nexec {} --exact {CHILD} --nocapture --quiet\n",
                    quote(test_binary.to_str().unwrap())
                );
                write_program(&root.join("niumad"), &niumad).unwrap();
                for program in ["git", "gh"] {
                    write_program(&root.join("bin").join(program), FAKE).unwrap();
                }
                write_shims(&root.join("shims"), &root.join("niumad")).unwrap();
                Self { root }
            }

            /// Runs `program` as a run's shell would, and returns the arguments
            /// the real one got, if it was reached.
            fn run(
                &self,
                program: &str,
                args: &[&str],
                policy: Option<&Policy>,
                env: &[(&str, &str)],
            ) -> (Output, Option<Vec<String>>) {
                let log = self.root.join("log");
                let _ = fs::remove_file(&log);
                let path = std::env::join_paths([
                    self.root.join("shims"),
                    self.root.join("bin"),
                    "/usr/bin".into(),
                    "/bin".into(),
                ])
                .unwrap();
                let mut command = Command::new("/bin/sh");
                command
                    .args(["-c", &format!("{program} \"$@\""), "sh"])
                    .args(args)
                    .env("PATH", path)
                    .env("FAKE_LOG", &log)
                    .env("FAKE_BRANCH", "feature")
                    .env("FAKE_DEFAULT", "main")
                    .env_remove("NIUMA_GATE")
                    .envs(env.iter().copied());
                if let Some(policy) = policy {
                    command.env("NIUMA_GATE", serde_json::to_string(policy).unwrap());
                }
                let output = command.output().unwrap();
                let got = fs::read_to_string(&log)
                    .ok()
                    .map(|log| log.split_terminator('\0').map(str::to_owned).collect());
                (output, got)
            }
        }

        fn assert_refused(run: (Output, Option<Vec<String>>)) {
            let (output, got) = run;
            let message = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(126), "{message}");
            assert!(message.contains("needs_decision"), "{message}");
            assert_eq!(got, None);
        }

        fn assert_ran(run: (Output, Option<Vec<String>>)) {
            let (output, got) = run;
            let message = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(0), "{message}");
            assert!(got.is_some(), "{message}");
        }

        #[test]
        fn arguments_and_exit_codes_pass_through() {
            let fixture = Fixture::new();
            let args = [
                "commit",
                "-m",
                "it's a \"test\" of $HOME `x` \\ *",
                "",
                "two\nlines",
            ];
            for policy in [None, Some(Policy::default())] {
                let (output, got) =
                    fixture.run("git", &args, policy.as_ref(), &[("FAKE_EXIT", "3")]);
                assert_eq!(output.status.code(), Some(3));
                assert_eq!(got.unwrap(), args);
            }
            // Without a policy nothing is judged.
            assert_ran(fixture.run("gh", &["repo", "delete", "o/r"], None, &[]));
        }

        #[test]
        fn pushes_to_protected_branches_need_the_owner() {
            let fixture = Fixture::new();
            let plain = Policy::default();
            let unlocked = Policy {
                unlocked: true,
                ..Policy::default()
            };
            let on = |branch| [("FAKE_BRANCH", branch)];
            assert_refused(fixture.run("git", &["push"], Some(&plain), &on("main")));
            assert_refused(fixture.run(
                "git",
                &["-C", ".", "push", "origin"],
                Some(&plain),
                &on("main"),
            ));
            assert_ran(fixture.run("git", &["push"], Some(&plain), &on("feature")));
            assert_ran(fixture.run("git", &["push"], Some(&unlocked), &on("main")));
            // The remote's default branch counts as much as `main`.
            let trunk = [("FAKE_BRANCH", "trunk"), ("FAKE_DEFAULT", "trunk")];
            assert_refused(fixture.run("git", &["push"], Some(&plain), &trunk));
            assert_refused(fixture.run("gh", &["repo", "delete", "o/r"], Some(&unlocked), &[]));
        }

        #[test]
        fn public_runs_cannot_push_or_write_with_gh() {
            let fixture = Fixture::new();
            let public = Policy {
                public: true,
                unlocked: true,
                ..Policy::default()
            };
            assert_refused(fixture.run("git", &["push", "origin", "fix"], Some(&public), &[]));
            assert_refused(fixture.run(
                "gh",
                &["pr", "comment", "1", "-b", "hi"],
                Some(&public),
                &[],
            ));
            assert_ran(fixture.run("gh", &["pr", "view", "1"], Some(&public), &[]));
            assert_ran(fixture.run("git", &["fetch"], Some(&public), &[]));
        }

        #[test]
        fn shims_follow_the_daemon_when_it_moves() {
            let fixture = Fixture::new();
            let folder = fixture.root.join("shims");
            write_shims(&folder, Path::new("/elsewhere/niumad")).unwrap();
            for program in PROGRAMS {
                let text = fs::read_to_string(folder.join(program)).unwrap();
                assert!(text.contains("'/elsewhere/niumad' gate"), "{text}");
            }
        }
    }
}
