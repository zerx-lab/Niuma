//! Updates and restarts of this daemon, asked for in the app or with
//! `niumad update`. A restart is a shutdown (the tasks go back to the queue
//! with their sessions) after which the process becomes the installed program,
//! so it needs no service manager. A new version that does not get as far as
//! the hub is replaced by the one before it.

use std::{
    fs, io,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context as _, Result, bail, ensure};
use niuma_core::model::{Commanded, HostCommand, Settings, Upkeep};
use niuma_hub::{Error as HubError, Release, Releases, newer};
use serde::{Deserialize, Serialize};
use tokio::{process::Command, sync::Notify};

use crate::{
    ctx::Ctx,
    home::{Home, niumad_path, write_atomic},
    status,
    sync::sha,
    tasks::tr,
};

const VERSION: &str = env!("CARGO_PKG_VERSION");
/// The digests of a release's files, as `sha256sum` prints them.
const SUMS: &str = "SHA256SUMS";
/// The update that has not reached the hub yet, in `~/.niuma`.
const TRIAL: &str = "update.json";
/// The program from before it, in `~/.niuma`.
const BEFORE: &str = "niumad.old";
/// A new version that was started this often without reaching the hub goes.
const STARTS: u32 = 3;
const UNPACK_LIMIT: Duration = Duration::from_secs(120);
const PROBE_LIMIT: Duration = Duration::from_secs(20);

/// Where this daemon is with an update or a restart.
#[derive(Default)]
pub struct Keeper {
    now: Mutex<Upkeep>,
    again: AtomicBool,
    connected: Notify,
}

impl Keeper {
    pub fn view(&self) -> Upkeep {
        self.lock().clone()
    }

    /// Whether the daemon starts again once it has stopped.
    pub fn restarting(&self) -> bool {
        self.again.load(Ordering::Acquire)
    }

    /// It was told to stop for good meanwhile.
    pub fn stay_down(&self) {
        self.again.store(false, Ordering::Release);
    }

    pub(crate) fn set(&self, upkeep: Upkeep) {
        *self.lock() = upkeep;
    }

    /// The hub is reached, so this version stays.
    pub(crate) fn connected(&self) {
        self.connected.notify_one();
    }

    /// Waits for that; for one waiter.
    pub(crate) async fn until_connected(&self) {
        self.connected.notified().await;
    }

    /// The Worker was deployed by hand; whether that ends a failure.
    pub(crate) fn deployed_by_hand(&self) -> bool {
        let mut now = self.lock();
        let failed = matches!(*now, Upkeep::DeployFailed { .. });
        if failed {
            *now = Upkeep::Ready;
        }
        failed
    }

    /// False while something else is under way.
    pub(crate) fn begin(&self, first: Upkeep) -> bool {
        let mut now = self.lock();
        if matches!(
            *now,
            Upkeep::Updating | Upkeep::Restarting | Upkeep::Deploying
        ) {
            return false;
        }
        *now = first;
        true
    }

    fn lock(&self) -> MutexGuard<'_, Upkeep> {
        self.now.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Answers the command `id` of an owner, then carries it out.
pub async fn command(ctx: Arc<Ctx>, id: String, command: HostCommand) {
    let begun = ctx.upkeep.begin(match command {
        HostCommand::Update => Upkeep::Updating,
        HostCommand::Restart => Upkeep::Restarting,
    });
    let answer = if begun {
        Commanded::Accepted
    } else {
        Commanded::Busy
    };
    if let Err(error) = ctx.hub.answer_command(&id, answer).await {
        tracing::warn!("cannot answer a command: {error}");
    }
    if !begun {
        return;
    }
    tracing::info!(?command, "the owner's command");
    if command == HostCommand::Update {
        report(&ctx).await;
        match install(&ctx.home, &ctx.settings()).await {
            Ok(version) => {
                tracing::info!(version, "installed an update");
                ctx.upkeep.set(Upkeep::Restarting);
            }
            Err(error) => {
                let message = format!("{error:#}");
                tracing::warn!("cannot update: {message}");
                ctx.upkeep.set(Upkeep::Failed { message });
                report(&ctx).await;
                return;
            }
        }
    }
    report(&ctx).await;
    restart(&ctx);
}

/// Stops the daemon, and has it start again after that.
pub fn restart(ctx: &Ctx) {
    // One that stops already was told to by someone else.
    if !ctx.stopping() {
        ctx.upkeep.again.store(true, Ordering::Release);
        ctx.stop();
    }
}

pub(crate) async fn report(ctx: &Arc<Ctx>) {
    if let Err(error) = status::report(ctx).await {
        tracing::warn!("cannot report the upkeep: {error:#}");
    }
}

/// Puts the latest release in the place of the installed program and returns
/// its version. The daemon that runs goes on as it is until it restarts.
pub async fn install(home: &Home, settings: &Settings) -> Result<String> {
    let releases = Releases::default();
    let release = releases
        .latest()
        .await
        .map_err(|error| offline(settings, &error))?
        .with_context(|| {
            tr!(
                settings,
                "还没有发布过版本",
                "nothing has been released yet"
            )
        })?;
    ensure!(
        newer(&release.version, VERSION),
        tr!(
            settings,
            "{} 已经是最新版本",
            "{} is the latest version already",
            VERSION
        )
    );
    let archive = archive_name().with_context(|| {
        tr!(
            settings,
            "没有适合这个系统的安装包",
            "there is no build for this system"
        )
    })?;
    let archive = fetch(&releases, &release, &archive, settings).await?;

    let work = home.path(&format!("update-{}", std::process::id()));
    let program = fs::canonicalize(niumad_path()?)?;
    let installed = async {
        let new = unpack(&archive, &work).await?;
        probe(&new, &release.version).await?;
        swap(home, &program, &new, &release.version)
    }
    .await;
    if let Err(error) = fs::remove_dir_all(&work) {
        tracing::warn!("cannot remove {}: {error}", work.display());
    }
    installed.with_context(|| tr!(settings, "装不上 {}", "cannot install {}", release.version))?;
    Ok(release.version)
}

fn offline(settings: &Settings, error: &HubError) -> anyhow::Error {
    anyhow::anyhow!(match error {
        HubError::Offline => tr!(settings, "连不上 GitHub", "cannot reach GitHub"),
        HubError::Busy { .. } => tr!(
            settings,
            "GitHub 限制了请求次数，过一会儿再试",
            "GitHub takes no more requests for now; try again later"
        ),
        other => tr!(settings, "GitHub 出错：{}", "GitHub failed: {}", other),
    })
}

/// The file `install.sh` takes too; none where no release is built for.
fn archive_name() -> Option<String> {
    let target = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "aarch64-apple-darwin",
        ("macos", "x86_64") => "x86_64-apple-darwin",
        ("linux", "aarch64") => "aarch64-unknown-linux-gnu",
        ("linux", "x86_64") => "x86_64-unknown-linux-gnu",
        _ => return None,
    };
    Some(format!("niumad-{target}.tar.gz"))
}

/// A file of the release, checked against its digest.
async fn fetch(
    releases: &Releases,
    release: &Release,
    name: &str,
    settings: &Settings,
) -> Result<Vec<u8>> {
    let get = async |name: &str| {
        let asset = release.asset(name).with_context(|| {
            tr!(
                settings,
                "{} 里没有 {}",
                "{} has no {}",
                release.version,
                name
            )
        })?;
        releases
            .download(asset)
            .await
            .map_err(|error| offline(settings, &error))
    };
    let sums = get(SUMS).await?;
    let bytes = get(name).await?;
    ensure!(
        digest_of(&String::from_utf8_lossy(&sums), name) == Some(sha(&bytes).as_str()),
        tr!(
            settings,
            "{} 的校验和不对",
            "the checksum of {} is wrong",
            name
        )
    );
    Ok(bytes)
}

fn digest_of<'a>(sums: &'a str, name: &str) -> Option<&'a str> {
    sums.lines().find_map(|line| {
        let (digest, file) = line.split_once(char::is_whitespace)?;
        (file.trim_start_matches([' ', '*']) == name).then_some(digest)
    })
}

/// Unpacks the archive in `work` and returns the program in it.
async fn unpack(archive: &[u8], work: &Path) -> Result<PathBuf> {
    fs::create_dir_all(work)?;
    let packed = work.join("niumad.tar.gz");
    fs::write(&packed, archive)?;
    let mut tar = Command::new("tar");
    tar.arg("-xzf")
        .arg(&packed)
        .arg("-C")
        .arg(work)
        .arg("niumad");
    output(tar, UNPACK_LIMIT).await?;
    Ok(work.join("niumad"))
}

/// Whether the program runs on this machine and is what it should be: one
/// built for a newer system library does not even start.
async fn probe(program: &Path, version: &str) -> Result<()> {
    let mut command = Command::new(program);
    command.arg("--version");
    let said = output(command, PROBE_LIMIT).await?;
    ensure!(
        said.trim() == format!("niumad {version}"),
        "it says it is {:?}",
        said.trim()
    );
    Ok(())
}

/// What the command prints; what it says went wrong is the error.
pub(crate) async fn output(mut command: Command, limit: Duration) -> Result<String> {
    let running = command.stdin(Stdio::null()).kill_on_drop(true).output();
    let output = tokio::time::timeout(limit, running).await??;
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        bail!("{}: {}", output.status, error.trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// An update on trial.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Trial {
    from: String,
    to: String,
    program: PathBuf,
    /// How often the new version was started.
    starts: u32,
}

impl Trial {
    fn load(home: &Home) -> Result<Option<Self>> {
        match fs::read(home.path(TRIAL)) {
            Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn save(&self, home: &Home) -> Result<()> {
        write_atomic(&home.path(TRIAL), &serde_json::to_vec_pretty(self)?)?;
        Ok(())
    }
}

/// Installs `new` over `program`, which is kept until the new one has proved
/// itself.
fn swap(home: &Home, program: &Path, new: &Path, version: &str) -> Result<()> {
    fs::copy(program, home.path(BEFORE))?;
    let trial = Trial {
        from: VERSION.to_owned(),
        to: version.to_owned(),
        program: program.to_owned(),
        starts: 0,
    };
    trial.save(home)?;
    replace(program, new).inspect_err(|_| settled(home))
}

/// Renamed into place, so a running daemon keeps its file.
fn replace(program: &Path, with: &Path) -> Result<()> {
    let folder = program.parent().context("niumad is in no folder")?;
    let beside = folder.join(".niumad.new");
    let put = || {
        fs::copy(with, &beside)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&beside, fs::Permissions::from_mode(0o755))?;
        }
        // Synced first, or a power cut can leave the name with an empty file.
        fs::File::open(&beside)?.sync_all()?;
        fs::rename(&beside, program)
    };
    put()
        .inspect_err(|_| {
            // Its own error is the one to report.
            let _ = fs::remove_file(&beside);
        })
        .with_context(|| format!("cannot write {}", program.display()))
}

/// What became of the last update, as a daemon starts.
#[derive(Debug, PartialEq)]
pub(crate) enum Start {
    Usual,
    /// This version did not work and the one before it is back: start that.
    PutBack,
    /// This is the version from before one that did not work.
    After(String),
}

/// Looks at the update on trial. A problem with that never keeps the daemon
/// from starting.
pub(crate) fn start(home: &Home) -> Start {
    look(home).unwrap_or_else(|error| {
        tracing::warn!("cannot follow up on the last update: {error:#}");
        settled(home);
        Start::Usual
    })
}

fn look(home: &Home) -> Result<Start> {
    let Some(mut trial) = Trial::load(home)? else {
        return Ok(Start::Usual);
    };
    if trial.to != VERSION {
        settled(home);
        return Ok(if trial.from == VERSION {
            Start::After(trial.to)
        } else {
            Start::Usual
        });
    }
    if trial.starts >= STARTS {
        tracing::warn!("{} does not work; back to {}", trial.to, trial.from);
        replace(&trial.program, &home.path(BEFORE))?;
        return Ok(Start::PutBack);
    }
    trial.starts += 1;
    trial.save(home)?;
    Ok(Start::Usual)
}

/// The daemon reached the hub, from where it can be updated again: the program
/// from before is not needed any more.
pub(crate) fn settled(home: &Home) {
    for name in [TRIAL, BEFORE] {
        match fs::remove_file(home.path(name)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                tracing::warn!("cannot remove {name}: {error}");
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home() -> Home {
        let name = format!("niumad-upkeep-{:016x}", rand::random::<u64>());
        Home::at(std::env::temp_dir().join(name)).unwrap()
    }

    #[test]
    fn the_digest_is_that_of_the_whole_name() {
        let sums = "aa  niumad-x.tar.gz.sig\nbb  niumad-x.tar.gz\ncc *other\n";
        assert_eq!(digest_of(sums, "niumad-x.tar.gz"), Some("bb"));
        assert_eq!(digest_of(sums, "other"), Some("cc"));
        assert_eq!(digest_of(sums, "niumad"), None);
    }

    #[test]
    fn a_version_that_never_reaches_the_hub_is_put_back() {
        let home = home();
        let program = home.path("niumad");
        fs::write(&program, "new").unwrap();
        fs::write(home.path(BEFORE), "old").unwrap();
        let trial = Trial {
            from: "0.0.1".to_owned(),
            to: VERSION.to_owned(),
            program: program.clone(),
            starts: 0,
        };
        trial.save(&home).unwrap();

        for _ in 0..STARTS {
            assert_eq!(start(&home), Start::Usual);
            assert_eq!(fs::read(&program).unwrap(), b"new");
        }
        assert_eq!(start(&home), Start::PutBack);
        assert_eq!(fs::read(&program).unwrap(), b"old");
        fs::remove_dir_all(home.path("")).unwrap();
    }

    #[test]
    fn the_version_from_before_says_once_what_happened() {
        let home = home();
        let trial = Trial {
            from: VERSION.to_owned(),
            to: "99.0.0".to_owned(),
            program: home.path("niumad"),
            starts: STARTS,
        };
        trial.save(&home).unwrap();
        assert_eq!(start(&home), Start::After("99.0.0".to_owned()));
        assert_eq!(start(&home), Start::Usual);
        fs::remove_dir_all(home.path("")).unwrap();
    }

    #[test]
    fn a_version_that_reached_the_hub_stays() {
        let home = home();
        let program = home.path("niumad");
        fs::write(&program, "old").unwrap();
        let new = home.path("new");
        fs::write(&new, "new").unwrap();
        swap(&home, &program, &new, VERSION).unwrap();
        assert_eq!(fs::read(&program).unwrap(), b"new");
        assert_eq!(fs::read(home.path(BEFORE)).unwrap(), b"old");

        assert_eq!(start(&home), Start::Usual);
        settled(&home);
        for _ in 0..=STARTS {
            assert_eq!(start(&home), Start::Usual);
        }
        assert_eq!(fs::read(&program).unwrap(), b"new");
        fs::remove_dir_all(home.path("")).unwrap();
    }

    #[test]
    fn one_command_at_a_time() {
        let keeper = Keeper::default();
        assert!(keeper.begin(Upkeep::Updating));
        assert!(!keeper.begin(Upkeep::Restarting));
        keeper.set(Upkeep::Failed {
            message: "no".to_owned(),
        });
        assert!(keeper.begin(Upkeep::Restarting));
    }
}
