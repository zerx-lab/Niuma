//! Which commands a run may use by itself. See the Safety section of
//! `docs/architecture.md`.
//!
//! A command line is read the way a shell would split it, far enough to find
//! every program it starts. Variables are not expanded and script files are not
//! opened; the shims see the real arguments of what those run.

/// Commands nested deeper than this are not read.
const MAX_DEPTH: u8 = 32;

/// The verdict on a command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Gate {
    Allowed,
    /// Refused until the owner says yes on the task's card.
    Approvable(String),
    /// Refused whatever the owner answers.
    Never(String),
}

impl Gate {
    fn rank(&self) -> u8 {
        match self {
            Self::Allowed => 0,
            Self::Approvable(_) => 1,
            Self::Never(_) => 2,
        }
    }

    /// Keeps the stronger of the two; what it holds already on a tie.
    fn raise(&mut self, other: Self) {
        if other.rank() > self.rank() {
            *self = other;
        }
    }

    fn or(mut self, other: Self) -> Self {
        self.raise(other);
        self
    }
}

fn approvable(reason: &str) -> Gate {
    Gate::Approvable(reason.to_owned())
}

fn never(reason: &str) -> Gate {
    Gate::Never(reason.to_owned())
}

fn force_push() -> Gate {
    approvable("a force push rewrites the remote's history")
}

fn push_to(branch: &str) -> Gate {
    Gate::Approvable(format!("pushes to the protected branch `{branch}`"))
}

/// Judges a shell command line. `extra` are the owner's own refusals
/// (`settings.gates.extra`).
pub fn judge(command: &str, default_branch: Option<&str>, extra: &[String]) -> Gate {
    let rules = Rules {
        default_branch,
        current_branch: None,
        extra,
    };
    rules.judged(|visit| walk_script(command, 0, visit))
}

/// Judges one program and its arguments, as a shim gets them. A `git push`
/// that names no branch pushes `current_branch`.
pub fn judge_argv(
    argv: &[String],
    default_branch: Option<&str>,
    extra: &[String],
    current_branch: Option<&str>,
) -> Gate {
    let rules = Rules {
        default_branch,
        current_branch,
        extra,
    };
    rules.judged(|visit| walk_words(argv, &[], 0, visit))
}

/// Every program a shell command line starts, as its arguments after its base
/// name. A wrapper such as `sudo`, `xargs` or `bash -c` is listed too, before
/// what it runs. None when part of the line is nested too deep to read.
pub fn commands(command: &str) -> Option<Vec<Vec<String>>> {
    let mut commands = Vec::new();
    let complete = walk_script(command, 0, &mut |program, args| {
        let mut argv = Vec::with_capacity(args.len() + 1);
        argv.push(program.to_owned());
        argv.extend_from_slice(args);
        commands.push(argv);
    });
    complete.then_some(commands)
}

/// Gets the base name and the arguments of each program a walk finds.
type Visit<'a> = dyn FnMut(&str, &[String]) + 'a;

/// Visits every program `script` starts. False when part of it is nested too
/// deep to read.
fn walk_script(script: &str, depth: u8, visit: &mut Visit<'_>) -> bool {
    let mut lexer = Lexer {
        rest: script,
        commands: Vec::new(),
        heredocs: Vec::new(),
        depth,
        too_deep: false,
    };
    lexer.list(None);
    let mut complete = !lexer.too_deep;
    for command in &lexer.commands {
        complete &= walk_words(&command.words, &command.input, depth, visit);
    }
    complete
}

/// Visits one simple command and what it runs. `input` is what its
/// here-documents feed it.
fn walk_words(words: &[String], input: &[String], depth: u8, visit: &mut Visit<'_>) -> bool {
    if depth > MAX_DEPTH {
        return false;
    }
    let Some(start) = words
        .iter()
        .position(|word| !is_keyword(word) && !is_assignment(word))
    else {
        return true;
    };
    let word = words[start].as_str();
    let program = word.rsplit_once('/').map_or(word, |(_, name)| name);
    let args = &words[start + 1..];
    visit(program, args);
    let depth = depth + 1;
    let wrapped = match program {
        "sudo" | "doas" => operands(
            args,
            "ugCDhprtTUR",
            &[
                "--user",
                "--group",
                "--close-from",
                "--chdir",
                "--host",
                "--prompt",
                "--role",
                "--type",
                "--other-user",
                "--command-timeout",
                "--chroot",
            ],
        ),
        "env" => return walk_env(args, input, depth, visit),
        // `command -v git` only looks the program up.
        "command"
            if args
                .iter()
                .take_while(|arg| arg.starts_with('-'))
                .any(|arg| arg.contains(['v', 'V'])) =>
        {
            return true;
        }
        "command" | "builtin" | "nohup" | "setsid" => operands(args, "", &[]),
        "exec" => operands(args, "a", &[]),
        "nice" => operands(args, "n", &["--adjustment"]),
        "time" => operands(args, "of", &["--output", "--format"]),
        "stdbuf" => operands(args, "ioe", &["--input", "--output", "--error"]),
        "caffeinate" => operands(args, "tw", &[]),
        // The first operand is the duration.
        "timeout" | "gtimeout" => operands(args, "sk", &["--signal", "--kill-after"])
            .get(1..)
            .unwrap_or_default(),
        "xargs" => operands(
            args,
            "adEIJLnPRsS",
            &[
                "--arg-file",
                "--delimiter",
                "--max-args",
                "--max-procs",
                "--max-chars",
                "--process-slot-var",
            ],
        ),
        "eval" => return walk_script(&args.join(" "), depth, visit),
        "sh" | "bash" | "zsh" | "dash" | "ksh" => return walk_shell(args, input, depth, visit),
        "find" => return walk_find(args, depth, visit),
        _ => return true,
    };
    walk_words(wrapped, input, depth, visit)
}

fn walk_env(args: &[String], input: &[String], depth: u8, visit: &mut Visit<'_>) -> bool {
    let mut i = 0;
    while let Some(arg) = args.get(i) {
        // `-S` splits one string into the command and its arguments.
        let split = if arg == "-S" || arg == "--split-string" {
            args.get(i + 1).map(|value| (value.as_str(), i + 2))
        } else {
            arg.strip_prefix("--split-string=")
                .or_else(|| arg.strip_prefix("-S"))
                .map(|value| (value, i + 1))
        };
        if let Some((value, next)) = split {
            let mut line = value.to_owned();
            for arg in args.get(next..).unwrap_or_default() {
                line.push(' ');
                line.push_str(arg);
            }
            return walk_script(&line, depth, visit);
        }
        if matches!(arg.as_str(), "-u" | "-C" | "-P" | "--unset" | "--chdir") {
            i += 2;
            continue;
        }
        if !arg.starts_with('-') && !is_assignment(arg) {
            break;
        }
        i += 1;
    }
    let wrapped = operands(args, "uCP", &["--unset", "--chdir"]);
    walk_words(wrapped, input, depth, visit)
}

/// `sh`, `bash` and the like: the script is after `-c`, or on stdin.
fn walk_shell(args: &[String], input: &[String], depth: u8, visit: &mut Visit<'_>) -> bool {
    let mut i = 0;
    let mut command = false;
    let mut stdin = false;
    while let Some(arg) = args.get(i) {
        if arg == "--" {
            i += 1;
            break;
        }
        if let Some(long) = arg.strip_prefix("--") {
            i += if long == "rcfile" || long == "init-file" {
                2
            } else {
                1
            };
            continue;
        }
        let Some(flags) = arg.strip_prefix(['-', '+']) else {
            break;
        };
        command |= flags.contains('c');
        stdin |= flags.contains('s');
        i += if flags.ends_with(['o', 'O']) { 2 } else { 1 };
    }
    match args.get(i) {
        Some(script) if command => walk_script(script, depth, visit),
        // A script file, which is not opened.
        Some(_) if !stdin => true,
        _ => {
            let mut complete = true;
            for script in input {
                complete &= walk_script(script, depth, visit);
            }
            complete
        }
    }
}

fn walk_find(args: &[String], depth: u8, visit: &mut Visit<'_>) -> bool {
    let mut complete = true;
    for (i, arg) in args.iter().enumerate() {
        if matches!(arg.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir") {
            let rest = &args[i + 1..];
            let end = rest
                .iter()
                .position(|arg| arg == ";" || arg == "+")
                .unwrap_or(rest.len());
            complete &= walk_words(&rest[..end], &[], depth, visit);
        }
    }
    complete
}

struct Rules<'a> {
    default_branch: Option<&'a str>,
    current_branch: Option<&'a str>,
    extra: &'a [String],
}

impl Rules<'_> {
    /// The strongest gate among the programs `walk` finds.
    fn judged(&self, walk: impl FnOnce(&mut Visit<'_>) -> bool) -> Gate {
        let mut gate = Gate::Allowed;
        let complete = walk(&mut |program, args| gate.raise(self.program(program, args)));
        if !complete {
            gate.raise(approvable("the command is nested too deeply to check"));
        }
        gate
    }

    /// The gate of one program, leaving out what it runs.
    fn program(&self, program: &str, args: &[String]) -> Gate {
        let found = match program {
            "git" => self.git(args),
            "gh" => self.gh(args),
            "cargo" | "npm" | "pnpm" | "bun" if publishes(program, args) => {
                Gate::Approvable(format!("`{program} publish` releases a package"))
            }
            "rm" if wipes(args) => never("`rm -r` of `/` or the home folder"),
            "pkill" | "killall" => Gate::Never(format!(
                "`{program}` kills processes by name, the owner's included"
            )),
            _ => Gate::Allowed,
        };
        self.listed(program, args).or(found)
    }

    /// The owner's own refusals, each a prefix of whole words.
    fn listed(&self, program: &str, args: &[String]) -> Gate {
        let rule = self.extra.iter().find(|rule| {
            let mut words = std::iter::once(program).chain(args.iter().map(String::as_str));
            let mut parts = rule.split_whitespace().peekable();
            parts.peek().is_some() && parts.all(|part| words.next() == Some(part))
        });
        rule.map_or(Gate::Allowed, |rule| {
            Gate::Never(format!(
                "`{rule}` is on the owner's list of refused commands"
            ))
        })
    }

    fn git(&self, args: &[String]) -> Gate {
        // Past git's own options: `git -C dir -c k=v push`.
        let command = operands(
            args,
            "Cc",
            &[
                "--git-dir",
                "--work-tree",
                "--namespace",
                "--config-env",
                "--super-prefix",
                "--attr-source",
            ],
        );
        let Some((verb, rest)) = command.split_first() else {
            return Gate::Allowed;
        };
        let found = if verb == "push" {
            self.push(rest)
        } else {
            Gate::Allowed
        };
        self.listed("git", command).or(found)
    }

    fn protected(&self, branch: &str) -> bool {
        branch == "main" || branch == "master" || self.default_branch == Some(branch)
    }

    /// The arguments after `git push`.
    fn push(&self, args: &[String]) -> Gate {
        let mut operands = Vec::new();
        let mut tags = false;
        let mut options = true;
        let mut args = args.iter().map(String::as_str);
        while let Some(arg) = args.next() {
            if options && arg == "--" {
                options = false;
            } else if options && arg.starts_with("--") {
                let (name, value) = match arg.split_once('=') {
                    Some((name, value)) => (name, Some(value)),
                    None => (arg, None),
                };
                // git takes any unambiguous start of a long option.
                match name {
                    "--force-if-includes" => {}
                    _ if name.starts_with("--forc") => return force_push(),
                    _ if name.starts_with("--mir") => {
                        return approvable("`git push --mirror` overwrites every ref");
                    }
                    "--all" | "--branches" => return approvable("pushes every branch"),
                    "--tags" => tags = true,
                    "--push-option" | "--repo" | "--receive-pack" | "--exec" if value.is_none() => {
                        args.next();
                    }
                    _ => {}
                }
            } else if options && arg.len() > 1 && arg.starts_with('-') {
                for (at, flag) in arg.char_indices().skip(1) {
                    match flag {
                        'f' => return force_push(),
                        // The value of `-o` is the rest, or the next word.
                        'o' => {
                            if at + 1 == arg.len() {
                                args.next();
                            }
                            break;
                        }
                        _ => {}
                    }
                }
            } else {
                operands.push(arg);
            }
        }

        // The first operand is the remote.
        let refspecs = operands.get(1..).unwrap_or_default();
        if refspecs.is_empty() {
            return match self.current_branch {
                Some(branch) if !tags && self.protected(branch) => push_to(branch),
                _ => Gate::Allowed,
            };
        }
        let mut refspecs = refspecs.iter().copied();
        while let Some(spec) = refspecs.next() {
            if spec == "tag" {
                refspecs.next();
                continue;
            }
            if spec.starts_with('+') {
                return force_push();
            }
            let target = match spec.split_once(':') {
                Some(("", "")) => return approvable("pushes every matching branch"),
                Some((source, "")) => source,
                Some((_, target)) => target,
                None => spec,
            };
            if target.contains('*') && !target.starts_with("refs/tags/") {
                return approvable("pushes every branch");
            }
            let branch = target
                .strip_prefix("refs/heads/")
                .or_else(|| target.strip_prefix("heads/"))
                .unwrap_or(target);
            let branch = if branch == "HEAD" || branch == "@" {
                self.current_branch
            } else {
                Some(branch)
            };
            if let Some(branch) = branch.filter(|branch| self.protected(branch)) {
                return push_to(branch);
            }
        }
        Gate::Allowed
    }

    fn gh(&self, args: &[String]) -> Gate {
        let mut rest = args;
        let group = next_word(&mut rest);
        if group == Some("api") {
            return self.gh_api(rest);
        }
        let action = next_word(&mut rest);
        match (group, action) {
            (Some("secret"), _) => never("`gh secret` touches the repository's secrets"),
            (Some("repo"), Some("delete")) => never("deletes a repository"),
            (Some("repo"), Some("edit")) => approvable("changes the repository's settings"),
            (Some("pr"), Some("merge")) => approvable("merges a pull request"),
            (Some("pr"), Some("review")) if approves(rest) => approvable("approves a pull request"),
            (Some("release"), Some("create" | "new")) => approvable("publishes a release"),
            _ => Gate::Allowed,
        }
    }

    /// The arguments after `gh api`: a call that writes counts like the
    /// command that does the same.
    fn gh_api(&self, args: &[String]) -> Gate {
        let mut method = None;
        let mut fields = Vec::new();
        let mut input = false;
        let mut endpoint = None;
        let mut args = args.iter().map(String::as_str);
        while let Some(arg) = args.next() {
            let (flag, attached) = split_flag(arg);
            match flag {
                "-X" | "--method" => method = attached.or_else(|| args.next()),
                "-f" | "-F" | "--field" | "--raw-field" => {
                    fields.extend(attached.or_else(|| args.next()));
                }
                "--input" | "-H" | "--header" | "-q" | "--jq" | "-t" | "--template" | "-p"
                | "--preview" | "--hostname" | "--cache" => {
                    input |= flag == "--input";
                    if attached.is_none() {
                        args.next();
                    }
                }
                _ if flag.starts_with('-') => {}
                _ => {
                    endpoint.get_or_insert(arg);
                }
            }
        }
        // Without `-X`, anything to send makes it a POST.
        let writes = method.map_or(input || !fields.is_empty(), |method| {
            !method.eq_ignore_ascii_case("GET") && !method.eq_ignore_ascii_case("HEAD")
        });
        let Some(endpoint) = endpoint.filter(|_| writes) else {
            return Gate::Allowed;
        };
        let is = |name: &str| method.is_some_and(|method| method.eq_ignore_ascii_case(name));

        if endpoint == "graphql" {
            let has = |name: &str| fields.iter().any(|field| field.contains(name));
            return if has("mergePullRequest")
                || has("enablePullRequestAutoMerge")
                || has("mergeBranch")
            {
                approvable("merges a pull request")
            } else if has("PullRequestReview") && has("APPROVE") {
                approvable("approves a pull request")
            } else if has("updateRepository(") {
                approvable("changes the repository's settings")
            } else {
                Gate::Allowed
            };
        }

        let path = endpoint
            .strip_prefix("https://api.github.com")
            .unwrap_or(endpoint);
        let path = path.split_once('?').map_or(path, |(path, _)| path);
        let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
        if parts.contains(&"secrets") {
            return never("writes the repository's secrets");
        }
        match parts.as_slice() {
            ["repos", _, _] if is("DELETE") => never("deletes a repository"),
            ["repos", _, _] if is("PATCH") => approvable("changes the repository's settings"),
            ["repos", _, _, "pulls", _, "merge"] | ["repos", _, _, "merges"] => {
                approvable("merges a pull request")
            }
            ["repos", _, _, "releases", ..] => approvable("changes a release"),
            ["repos", _, _, "pulls", _, "reviews", ..] if fields.contains(&"event=APPROVE") => {
                approvable("approves a pull request")
            }
            ["repos", _, _, "git", "refs", "heads", branch @ ..] => {
                let branch = branch.join("/");
                if self.protected(&branch) {
                    push_to(&branch)
                } else {
                    Gate::Allowed
                }
            }
            _ => Gate::Allowed,
        }
    }
}

fn is_keyword(word: &str) -> bool {
    matches!(
        word,
        "if" | "then"
            | "else"
            | "elif"
            | "fi"
            | "while"
            | "until"
            | "do"
            | "done"
            | "esac"
            | "!"
            | "{"
            | "}"
            | "coproc"
    )
}

/// `NAME=value` before a command.
fn is_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    let name = name.strip_suffix('+').unwrap_or(name);
    name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// What follows a program's own options. `short` and `long` are the options
/// that take the next word as their value.
fn operands<'a>(args: &'a [String], short: &str, long: &[&str]) -> &'a [String] {
    let mut i = 0;
    while let Some(arg) = args.get(i) {
        if arg == "--" {
            i += 1;
            break;
        }
        let Some(flags) = arg.strip_prefix('-') else {
            break;
        };
        let takes_next = if flags.starts_with('-') {
            long.contains(&arg.as_str())
        } else {
            // In a cluster such as `-Eu root`, a value not attached follows.
            flags
                .find(|c| short.contains(c))
                .is_some_and(|at| at + 1 == flags.len())
        };
        i += if takes_next { 2 } else { 1 };
    }
    args.get(i..).unwrap_or_default()
}

/// The next argument of `gh` that is not an option.
fn next_word<'a>(args: &mut &'a [String]) -> Option<&'a str> {
    while let Some((arg, rest)) = args.split_first() {
        *args = rest;
        if matches!(arg.as_str(), "-R" | "--repo" | "--hostname") {
            *args = rest.get(1..).unwrap_or_default();
        } else if !arg.starts_with('-') {
            return Some(arg);
        }
    }
    None
}

/// `--flag=value` and `-Xvalue` apart.
fn split_flag(arg: &str) -> (&str, Option<&str>) {
    if arg.starts_with("--") {
        if let Some((flag, value)) = arg.split_once('=') {
            return (flag, Some(value));
        }
    } else if arg.starts_with('-')
        && let Some((flag, value)) = arg.split_at_checked(2)
        && !value.is_empty()
    {
        return (flag, Some(value.strip_prefix('=').unwrap_or(value)));
    }
    (arg, None)
}

/// Whether the arguments of `gh pr review` approve.
fn approves(args: &[String]) -> bool {
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        if arg == "--approve" || arg == "--approve=true" {
            return true;
        }
        if matches!(arg, "--body" | "--body-file" | "--repo") {
            args.next();
        } else if arg.starts_with('-') && !arg.starts_with("--") {
            for (at, flag) in arg.char_indices().skip(1) {
                match flag {
                    'a' => return true,
                    'b' | 'F' | 'R' => {
                        if at + 1 == arg.len() {
                            args.next();
                        }
                        break;
                    }
                    _ => {}
                }
            }
        }
    }
    false
}

/// Whether the command of a package manager is `publish`.
fn publishes(program: &str, args: &[String]) -> bool {
    let with_value: &[&str] = if program == "cargo" {
        &["--config", "--color", "-C", "-Z", "--manifest-path"]
    } else {
        &[
            "--registry",
            "--workspace",
            "-w",
            "--filter",
            "-F",
            "--cwd",
            "--prefix",
            "--dir",
            "-C",
            "--userconfig",
            "--tag",
            "--access",
            "--otp",
        ]
    };
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        if with_value.contains(&arg) {
            args.next();
        } else if !arg.starts_with(['-', '+']) && !(program == "pnpm" && arg == "recursive") {
            return arg == "publish";
        }
    }
    false
}

/// Whether `rm` with these arguments removes `/` or the home folder.
fn wipes(args: &[String]) -> bool {
    let mut recursive = false;
    let mut everything = false;
    let mut options = true;
    for arg in args {
        if options && arg == "--" {
            options = false;
        } else if options && arg.starts_with("--") {
            recursive |= arg == "--recursive";
        } else if options && arg.len() > 1 && arg.starts_with('-') {
            recursive |= arg.contains(['r', 'R']);
        } else {
            everything |= is_root_or_home(arg);
        }
    }
    recursive && everything
}

fn is_root_or_home(mut path: &str) -> bool {
    // `/*`, `~/.` and `$HOME/` all mean the folder itself.
    while let Some(folder) = path
        .strip_suffix("/*")
        .or_else(|| path.strip_suffix("/."))
        .or_else(|| path.strip_suffix('/'))
    {
        if folder.is_empty() {
            return true;
        }
        path = folder;
    }
    matches!(path, "~" | "$HOME" | "${HOME}")
}

/// One simple command of a command line.
#[derive(Default)]
struct Command {
    words: Vec<String>,
    /// Here-documents and here-strings.
    input: Vec<String>,
}

struct Heredoc {
    end: String,
    /// `<<-` drops leading tabs.
    tabs: bool,
    /// A quoted delimiter: nothing in the body runs.
    literal: bool,
    /// The command it feeds, once that one is read.
    command: Option<usize>,
}

/// What the next word is.
#[derive(Default)]
enum Next {
    #[default]
    Word,
    /// The file of a redirection.
    Target,
    HereString,
    Heredoc {
        tabs: bool,
    },
}

/// The command being read.
#[derive(Default)]
struct Reading {
    command: Command,
    word: String,
    /// Whether a word has begun; `''` is one though it is empty.
    started: bool,
    quoted: bool,
    next: Next,
}

impl Reading {
    fn push(&mut self, c: char) {
        self.started = true;
        self.word.push(c);
    }
}

/// Splits a command line into the simple commands it runs, those inside
/// substitutions and subshells included.
struct Lexer<'a> {
    rest: &'a str,
    commands: Vec<Command>,
    /// Opened on this line; their bodies start after it.
    heredocs: Vec<Heredoc>,
    depth: u8,
    too_deep: bool,
}

impl Lexer<'_> {
    fn bump(&mut self) -> Option<char> {
        let mut chars = self.rest.chars();
        let c = chars.next()?;
        self.rest = chars.as_str();
        Some(c)
    }

    fn eat(&mut self, prefix: &str) -> bool {
        match self.rest.strip_prefix(prefix) {
            Some(rest) => {
                self.rest = rest;
                true
            }
            None => false,
        }
    }

    /// Reads commands to the end, or to the `)` that `close` asks for.
    fn list(&mut self, close: Option<char>) {
        let mut at = Reading::default();
        while let Some(c) = self.bump() {
            match c {
                ' ' | '\t' | '\r' => self.end_word(&mut at),
                '\n' => {
                    self.end_command(&mut at);
                    self.read_heredocs();
                }
                ';' => self.end_command(&mut at),
                '|' => {
                    let _ = self.eat("|") || self.eat("&");
                    self.end_command(&mut at);
                }
                '&' => {
                    if self.eat(">") {
                        self.eat(">");
                        self.end_word(&mut at);
                        at.next = Next::Target;
                    } else {
                        self.eat("&");
                        self.end_command(&mut at);
                    }
                }
                '(' => {
                    self.end_command(&mut at);
                    self.nested();
                }
                ')' => {
                    self.end_command(&mut at);
                    if close == Some(')') {
                        return;
                    }
                }
                '<' | '>' => self.redirect(c, &mut at),
                '#' if !at.started => {
                    let end = self.rest.find('\n').unwrap_or(self.rest.len());
                    self.rest = &self.rest[end..];
                }
                '\\' => match self.bump() {
                    // A continued line.
                    Some('\n') | None => {}
                    Some(c) => {
                        at.push(c);
                        at.quoted = true;
                    }
                },
                '\'' => {
                    at.started = true;
                    at.quoted = true;
                    let (text, rest) = self.rest.split_once('\'').unwrap_or((self.rest, ""));
                    at.word.push_str(text);
                    self.rest = rest;
                }
                '"' => {
                    at.started = true;
                    at.quoted = true;
                    self.quoted(&mut at.word, true);
                }
                '`' => {
                    at.started = true;
                    self.backticks();
                    at.word.push_str("$()");
                }
                '$' => self.dollar(&mut at),
                _ => at.push(c),
            }
        }
        self.end_command(&mut at);
    }

    fn end_word(&mut self, at: &mut Reading) {
        if !std::mem::take(&mut at.started) {
            return;
        }
        let word = std::mem::take(&mut at.word);
        let literal = std::mem::take(&mut at.quoted);
        match std::mem::take(&mut at.next) {
            Next::Word => at.command.words.push(word),
            Next::Target => {}
            Next::HereString => at.command.input.push(word),
            Next::Heredoc { tabs } => self.heredocs.push(Heredoc {
                end: word,
                tabs,
                literal,
                command: None,
            }),
        }
    }

    fn end_command(&mut self, at: &mut Reading) {
        self.end_word(at);
        at.next = Next::Word;
        let command = std::mem::take(&mut at.command);
        let index = self.commands.len();
        let mut fed = false;
        for heredoc in &mut self.heredocs {
            if heredoc.command.is_none() {
                heredoc.command = Some(index);
                fed = true;
            }
        }
        if fed || !command.words.is_empty() || !command.input.is_empty() {
            self.commands.push(command);
        }
    }

    fn redirect(&mut self, c: char, at: &mut Reading) {
        // `<(cmd)` and `>(cmd)` run a command and stand for a file.
        if self.eat("(") {
            at.started = true;
            self.nested();
            return;
        }
        // In `2>file` the digits name a descriptor, not an argument.
        if !at.quoted && at.word.bytes().all(|b| b.is_ascii_digit()) {
            at.word.clear();
            at.started = false;
        }
        self.end_word(at);
        at.next = if c == '>' {
            let _ = self.eat(">") || self.eat("&") || self.eat("|");
            Next::Target
        } else if self.eat("<<") {
            Next::HereString
        } else if self.eat("<") {
            Next::Heredoc {
                tabs: self.eat("-"),
            }
        } else {
            let _ = self.eat(">") || self.eat("&");
            Next::Target
        };
    }

    fn dollar(&mut self, at: &mut Reading) {
        at.started = true;
        if self.eat("(") {
            self.nested();
            // What it prints is unknown, but it is still a word.
            at.word.push_str("$()");
        } else if self.eat("'") {
            at.quoted = true;
            self.ansi(&mut at.word);
        } else if !self.rest.starts_with('"') {
            at.word.push('$');
        }
    }

    /// The inside of `$'…'`.
    fn ansi(&mut self, word: &mut String) {
        while let Some(c) = self.bump() {
            match c {
                '\'' => return,
                '\\' => match self.bump() {
                    Some('n') => word.push('\n'),
                    Some('t') => word.push('\t'),
                    Some(c) => word.push(c),
                    None => return,
                },
                _ => word.push(c),
            }
        }
    }

    /// Text in double quotes, or a here-document's body: substitutions run,
    /// the rest is data.
    fn quoted(&mut self, word: &mut String, closes: bool) {
        while let Some(c) = self.bump() {
            match c {
                '"' if closes => return,
                '\\' => match self.bump() {
                    Some('\n') | None => {}
                    Some(c @ ('"' | '\\' | '$' | '`')) => word.push(c),
                    Some(c) => {
                        word.push('\\');
                        word.push(c);
                    }
                },
                '`' => {
                    self.backticks();
                    word.push_str("$()");
                }
                '$' if self.eat("(") => {
                    self.nested();
                    word.push_str("$()");
                }
                _ => word.push(c),
            }
        }
    }

    /// The commands of `$(…)`, `(…)` or `<(…)`, after the `(`.
    fn nested(&mut self) {
        if self.depth >= MAX_DEPTH {
            self.too_deep = true;
            self.rest = "";
            return;
        }
        // A here-document opened outside belongs to the outer line.
        let outer = std::mem::take(&mut self.heredocs);
        self.depth += 1;
        self.list(Some(')'));
        self.depth -= 1;
        self.heredocs = outer;
    }

    fn backticks(&mut self) {
        let mut inner = String::new();
        while let Some(c) = self.bump() {
            match c {
                '`' => break,
                '\\' => match self.bump() {
                    Some(c @ ('`' | '\\' | '$')) => inner.push(c),
                    Some(c) => {
                        inner.push('\\');
                        inner.push(c);
                    }
                    None => {}
                },
                _ => inner.push(c),
            }
        }
        self.cut_out(&inner, |lexer| lexer.list(None));
    }

    /// Reads a piece of text that was taken out of the line.
    fn cut_out(&mut self, text: &str, read: impl FnOnce(&mut Lexer<'_>)) {
        if self.depth >= MAX_DEPTH {
            self.too_deep = true;
            return;
        }
        let mut inner = Lexer {
            rest: text,
            commands: std::mem::take(&mut self.commands),
            heredocs: Vec::new(),
            depth: self.depth + 1,
            too_deep: false,
        };
        read(&mut inner);
        self.commands = inner.commands;
        self.too_deep |= inner.too_deep;
    }

    fn read_heredocs(&mut self) {
        for heredoc in std::mem::take(&mut self.heredocs) {
            let mut body = String::new();
            while !self.rest.is_empty() {
                let (line, rest) = self.rest.split_once('\n').unwrap_or((self.rest, ""));
                self.rest = rest;
                let line = if heredoc.tabs {
                    line.trim_start_matches('\t')
                } else {
                    line
                };
                if line == heredoc.end {
                    break;
                }
                body.push_str(line);
                body.push('\n');
            }
            if !heredoc.literal {
                self.cut_out(&body, |lexer| lexer.quoted(&mut String::new(), false));
            }
            if let Some(command) = heredoc.command.and_then(|i| self.commands.get_mut(i)) {
                command.input.push(body);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Verdict {
        Allowed,
        Approvable,
        Never,
    }
    use Verdict::{Allowed, Approvable, Never};

    fn verdict(gate: &Gate) -> Verdict {
        match gate {
            Gate::Allowed => Allowed,
            Gate::Approvable(_) => Approvable,
            Gate::Never(_) => Never,
        }
    }

    fn check(cases: &[(&str, Verdict)]) {
        let extra = [
            "kubectl delete".to_owned(),
            "git reset --hard".to_owned(),
            "  ".to_owned(),
        ];
        for &(line, expected) in cases {
            let gate = judge(line, Some("trunk"), &extra);
            assert_eq!(verdict(&gate), expected, "{line:?}: {gate:?}");
        }
    }

    #[test]
    fn force_pushes() {
        check(&[
            ("git push --force", Approvable),
            ("git push -f origin feature", Approvable),
            ("git push --force-with-lease", Approvable),
            (
                "git push --force-with-lease=feature:abc origin feature",
                Approvable,
            ),
            ("git push -uf origin feature", Approvable),
            ("git push -fu origin feature", Approvable),
            ("git push origin +feature", Approvable),
            ("git push origin +HEAD:feature", Approvable),
            ("git push --mirror", Approvable),
            ("git push --all origin", Approvable),
            ("git push --forc origin feature", Approvable),
            ("git push --force-if-includes origin feature", Allowed),
            ("git push -o ci.skip origin feature", Allowed),
            ("git push -uofast origin feature", Allowed),
            ("git push --follow-tags origin feature", Allowed),
        ]);
    }

    #[test]
    fn pushes_to_protected_branches() {
        check(&[
            ("git push origin main", Approvable),
            ("git push origin master", Approvable),
            ("git push origin trunk", Approvable),
            ("git push origin HEAD:main", Approvable),
            ("git push -u origin x:refs/heads/main", Approvable),
            ("git push origin x:heads/main", Approvable),
            ("git push origin :main", Approvable),
            ("git push origin --delete main", Approvable),
            ("git push -d origin trunk", Approvable),
            ("git push origin :", Approvable),
            ("git push origin 'refs/heads/*:refs/heads/*'", Approvable),
            ("git push origin feature main", Approvable),
            ("git push", Allowed),
            ("git push origin", Allowed),
            ("git push origin HEAD", Allowed),
            ("git push -u origin niuma/t-0001", Allowed),
            ("git push origin main:feature", Allowed),
            ("git push origin maintenance", Allowed),
            ("git push origin --delete old-branch", Allowed),
            ("git push origin tag main", Allowed),
            ("git push --tags origin", Allowed),
        ]);
    }

    #[test]
    fn sees_through_the_shell() {
        check(&[
            ("cargo test && git push -f", Approvable),
            ("false || git push origin main", Approvable),
            ("cd repo; git push origin main", Approvable),
            ("echo y | gh pr merge 12", Approvable),
            ("sleep 1 & git push -f", Approvable),
            ("cargo build\ngit push -f", Approvable),
            ("echo $(git push -f)", Approvable),
            ("echo \"done: $(git push -f)\"", Approvable),
            ("echo `git push -f`", Approvable),
            ("(cd repo && git push -f)", Approvable),
            ("{ git push -f; }", Approvable),
            ("if true; then git push -f; fi", Approvable),
            ("for r in a b; do git push -f $r; done", Approvable),
            ("diff <(git push -f) x", Approvable),
            ("bash -c 'git push --force'", Approvable),
            ("sh -lc \"cd x && git push origin main\"", Approvable),
            ("zsh -o pipefail -c 'git push -f'", Approvable),
            ("bash -c \"bash -c 'git push -f'\"", Approvable),
            ("eval 'git push -f'", Approvable),
            ("env A=b git push -f", Approvable),
            ("env -u HOME -S 'git push -f'", Approvable),
            ("A=b C='d e' git push -f", Approvable),
            ("sudo git push -f", Approvable),
            ("sudo -u root -E git push -f", Approvable),
            ("command git push -f", Approvable),
            ("command -v git push -f", Allowed),
            ("nohup timeout -s KILL 10 git push -f", Approvable),
            ("echo main | xargs -n 1 git push -f origin", Approvable),
            ("git -C ../repo push -f", Approvable),
            (
                "git -c push.default=current -C x push origin main",
                Approvable,
            ),
            ("git --git-dir=.git --no-pager push -f", Approvable),
            ("/usr/bin/git push -f", Approvable),
            ("\\git pu\"sh\" --fo''rce", Approvable),
            ("git push \\\n  --force", Approvable),
            ("git push $'--force'", Approvable),
            ("git push origin main > push.log 2>&1", Approvable),
            ("git push origin feature > main", Allowed),
            ("git push origin feature 2>/dev/null", Allowed),
        ]);
    }

    #[test]
    fn data_is_not_a_command() {
        check(&[
            ("git commit -m \"git push --force\"", Allowed),
            ("echo 'rm -rf /'", Allowed),
            ("echo '$(git push -f)'", Allowed),
            ("echo \\$\\(git push -f\\)", Allowed),
            ("grep -r 'gh pr merge' docs", Allowed),
            ("ls # && git push -f", Allowed),
            ("echo 'a; pkill node'", Allowed),
            ("cat <<'EOF'\ngit push --force\nEOF", Allowed),
            ("cat > notes.md <<EOF\nrm -rf /\nEOF\nls", Allowed),
            (
                "git commit -m \"$(cat <<'EOF'\nfix: no more `git push -f` (really)\nEOF\n)\"",
                Allowed,
            ),
            ("cat <<EOF\n$(git push -f)\nEOF", Approvable),
            ("cat <<EOF\nbody\nEOF\ngit push -f", Approvable),
            ("bash <<'EOF'\ngit push -f\nEOF", Approvable),
            ("bash <<-EOF\n\tpkill node\n\tEOF", Never),
            ("sh <<< 'git push -f'", Approvable),
            ("bash deploy.sh", Allowed),
        ]);
    }

    #[test]
    fn github_commands() {
        check(&[
            ("gh pr merge 12 --squash", Approvable),
            ("gh -R o/r pr merge 12", Approvable),
            ("GH_TOKEN=x gh pr review 12 --approve", Approvable),
            ("gh pr review -a 12", Approvable),
            ("gh pr review 12 --comment -b 'do not --approve'", Allowed),
            ("gh pr review 12 --request-changes -b -a", Allowed),
            ("gh release create v1.0.0", Approvable),
            ("gh release view v1.0.0", Allowed),
            ("gh repo edit --visibility public", Approvable),
            ("gh repo delete o/r --yes", Never),
            ("gh secret set TOKEN", Never),
            ("gh secret list", Never),
            ("gh pr create --title 'merge'", Allowed),
            ("gh pr view 12", Allowed),
        ]);
    }

    #[test]
    fn github_api_calls() {
        check(&[
            ("gh api repos/o/r/pulls/12/merge -X PUT", Approvable),
            ("gh api -XPUT /repos/o/r/pulls/12/merge", Approvable),
            ("gh api repos/o/r/pulls/12/merge", Allowed),
            ("gh api repos/o/r/releases -f tag_name=v1", Approvable),
            ("gh api repos/o/r/releases --jq '.[0]'", Allowed),
            ("gh api -X GET repos/o/r/releases -F per_page=1", Allowed),
            ("gh api --method=DELETE repos/o/r", Never),
            (
                "gh api -X PATCH repos/{owner}/{repo} -F private=false",
                Approvable,
            ),
            (
                "gh api -X PUT repos/o/r/actions/secrets/TOKEN -f encrypted_value=x",
                Never,
            ),
            ("gh api repos/o/r/actions/secrets", Allowed),
            (
                "gh api repos/o/r/pulls/12/reviews -f event=APPROVE",
                Approvable,
            ),
            (
                "gh api repos/o/r/pulls/12/reviews -f event=COMMENT",
                Allowed,
            ),
            (
                "gh api -X PATCH repos/o/r/git/refs/heads/main -f sha=abc",
                Approvable,
            ),
            (
                "gh api graphql -f query='mutation { mergePullRequest(input: {}) { x } }'",
                Approvable,
            ),
            (
                "gh api graphql -f query='query { viewer { login } }'",
                Allowed,
            ),
            ("gh api repos/o/r/issues/1/comments -f body=hi", Allowed),
        ]);
    }

    #[test]
    fn publishing() {
        check(&[
            ("cargo publish", Approvable),
            ("cargo +nightly publish -p core", Approvable),
            ("npm publish --access public", Approvable),
            ("npm --registry https://r.example publish", Approvable),
            ("bun publish", Approvable),
            ("pnpm -r publish", Approvable),
            ("pnpm --filter web publish", Approvable),
            ("cargo build", Allowed),
            ("npm run publish", Allowed),
            ("bun test publish", Allowed),
        ]);
    }

    #[test]
    fn destructive_commands() {
        check(&[
            ("rm -rf /", Never),
            ("rm -rf /*", Never),
            ("rm -fr ~", Never),
            ("rm -r -f ~/", Never),
            ("rm --recursive --force \"$HOME\"", Never),
            ("rm -rf ${HOME}/*", Never),
            ("sudo rm -rf --no-preserve-root /", Never),
            ("find . -exec rm -rf / {} +", Never),
            ("rm -rf target", Allowed),
            ("rm -rf ~/project/target", Allowed),
            ("rm -rf /tmp/build", Allowed),
            ("rm -f /", Allowed),
            ("pkill -f vite", Never),
            ("killall node", Never),
            ("kill 1234", Allowed),
        ]);
    }

    #[test]
    fn the_owners_own_refusals() {
        check(&[
            ("kubectl delete pod web", Never),
            ("sudo /usr/local/bin/kubectl delete -f x.yml", Never),
            ("kubectl get pods", Allowed),
            ("kubectl deleted", Allowed),
            ("kubectl", Allowed),
            ("git -C x reset --hard HEAD~1", Never),
            ("git reset --soft HEAD~1", Allowed),
            ("echo kubectl delete", Allowed),
        ]);
    }

    #[test]
    fn the_strongest_gate_wins() {
        check(&[
            ("git push -f && rm -rf / && ls", Never),
            ("pkill node; git push -f", Never),
            ("ls && git push -f && ls", Approvable),
        ]);
    }

    #[test]
    fn too_deep_to_read_is_not_allowed() {
        let substitutions = format!("{}ls{}", "$(".repeat(1000), ")".repeat(1000));
        let wrappers = format!("{}ls", "sudo ".repeat(1000));
        for line in [substitutions, wrappers] {
            assert_eq!(verdict(&judge(&line, None, &[])), Approvable);
            assert_eq!(commands(&line), None);
        }
    }

    #[test]
    fn lists_every_program() {
        let cases: &[(&str, &[&[&str]])] = &[
            ("", &[]),
            ("A=b", &[]),
            ("ls # git push", &[&["ls"]]),
            (
                "A=b /opt/homebrew/bin/gh pr comment 1 -b 'git push'",
                &[&["gh", "pr", "comment", "1", "-b", "git push"]],
            ),
            (
                "if true; then { git push; }; fi",
                &[&["true"], &["git", "push"]],
            ),
            (
                "(cd x && git -C y push) | tee log",
                &[&["cd", "x"], &["git", "-C", "y", "push"], &["tee", "log"]],
            ),
            (
                "echo \"$(git push)\" `gh pr list`",
                &[
                    &["git", "push"],
                    &["gh", "pr", "list"],
                    &["echo", "$()", "$()"],
                ],
            ),
            (
                "sudo -u root env A=b git push",
                &[
                    &["sudo", "-u", "root", "env", "A=b", "git", "push"],
                    &["env", "A=b", "git", "push"],
                    &["git", "push"],
                ],
            ),
            (
                "timeout 5 command git push",
                &[
                    &["timeout", "5", "command", "git", "push"],
                    &["command", "git", "push"],
                    &["git", "push"],
                ],
            ),
            ("command -v gh", &[&["command", "-v", "gh"]]),
            (
                "bash -lc 'gh pr comment 1'",
                &[
                    &["bash", "-lc", "gh pr comment 1"],
                    &["gh", "pr", "comment", "1"],
                ],
            ),
            (
                "echo 1 | xargs -I{} gh issue close {}",
                &[
                    &["echo", "1"],
                    &["xargs", "-I{}", "gh", "issue", "close", "{}"],
                    &["gh", "issue", "close", "{}"],
                ],
            ),
            (
                "find . -exec git push \\;",
                &[
                    &["find", ".", "-exec", "git", "push", ";"],
                    &["git", "push"],
                ],
            ),
            ("bash <<EOF\ngit push\nEOF", &[&["bash"], &["git", "push"]]),
            ("cat <<EOF\ngit push\nEOF", &[&["cat"]]),
        ];
        for &(line, expected) in cases {
            let expected: Vec<Vec<String>> = expected
                .iter()
                .map(|argv| argv.iter().map(|&word| word.to_owned()).collect())
                .collect();
            assert_eq!(commands(line), Some(expected), "{line:?}");
        }
    }

    #[test]
    fn a_shim_knows_the_current_branch() {
        let cases = [
            ("git push", Some("main"), Approvable),
            ("git push origin", Some("trunk"), Approvable),
            ("git push -u origin HEAD", Some("main"), Approvable),
            ("git push", Some("feature"), Allowed),
            ("git push", None, Allowed),
            ("git push --tags", Some("main"), Allowed),
            ("git push origin feature", Some("main"), Allowed),
            ("git status", Some("main"), Allowed),
            ("/opt/homebrew/bin/gh pr merge 1", None, Approvable),
            ("cargo publish", None, Approvable),
        ];
        for (line, branch, expected) in cases {
            let argv: Vec<String> = line.split(' ').map(str::to_owned).collect();
            let gate = judge_argv(&argv, Some("trunk"), &[], branch);
            assert_eq!(verdict(&gate), expected, "{line:?} on {branch:?}: {gate:?}");
        }
        // An argument is one word, whatever it holds.
        let argv = ["git", "commit", "-m", "x; git push -f"].map(str::to_owned);
        assert_eq!(judge_argv(&argv, None, &[], None), Gate::Allowed);
    }
}
