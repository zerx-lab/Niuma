//! `niumad run`: the daemon in the foreground, one per home folder.

use std::{
    fs::{self, File, TryLockError},
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Child, ExitCode},
    sync::Mutex,
};

use anyhow::{Context as _, Result};
use jiff::{ZonedDateTime, civil::Date};
use niuma_core::model::Upkeep;
use niuma_hub::Hub;
use tracing_subscriber::{EnvFilter, layer::SubscriberExt as _, util::SubscriberInitExt as _};

use super::{cloud, joined};
use crate::{
    ctx::Ctx,
    home::{Home, niumad_path},
    memory::Guard,
    queue, run,
    tasks::tr,
    upkeep::{self, Start},
};

const LOCK: &str = "niumad.lock";
const LOG_PREFIX: &str = "niumad-";
const KEPT_DAYS: i32 = 14;
/// Set by the launchd job, whose output file would grow without end.
pub(super) const UNDER_LAUNCHD: &str = "NIUMA_LAUNCHD";

/// Runs until it is told to stop; whether it is to start again.
pub(super) async fn run(home: Home) -> Result<bool> {
    let local = joined(&home)?;
    let mut lock = lock(&home)?.context("niumad 已经在运行")?;
    // For someone who looks; the lock itself is what counts.
    lock.set_len(0)?;
    write!(lock, "{}", std::process::id())?;
    logging(&home)?;
    let started = upkeep::start(&home);
    if started == Start::PutBack {
        return Ok(true);
    }
    let awake = keep_awake();
    tracing::info!(
        host = %local.host,
        primary = local.primary,
        version = env!("CARGO_PKG_VERSION"),
        "niumad starts"
    );
    if let Some(guard) = Guard::new() {
        tokio::spawn(guard.run());
    }
    // Runs that were killed left theirs.
    run::remove_temporary(home.path(run::TEMPORARY)).await;
    let hub = Hub::new(&local.hub, Some(local.token.clone()));
    let ctx = Ctx::open(home, local, hub).await?;
    if let Start::After(version) = started {
        let message = tr!(
            ctx.settings(),
            "{} 启动不了，已经换回 {}",
            "{} did not start; back on {}",
            version,
            env!("CARGO_PKG_VERSION")
        );
        ctx.upkeep.set(Upkeep::Failed { message });
    }
    if ctx.local.primary {
        tokio::spawn(cloud::keep_current(ctx.clone()));
    }
    queue::run_loop(ctx.clone()).await?;
    // It watches this process, which goes on under the next daemon.
    if let Some(mut awake) = awake {
        let _ = awake.kill();
        let _ = awake.wait();
    }
    Ok(ctx.upkeep.restarting())
}

/// Turns this process into the installed `niumad`, an updated one included. It
/// stays the one the service manager or the terminal started.
#[cfg(unix)]
pub(super) fn again() -> Result<ExitCode> {
    use std::os::unix::process::CommandExt as _;
    let program = niumad_path()?;
    let error = std::process::Command::new(&program).arg("run").exec();
    Err(error).with_context(|| format!("启动不了 {}", program.display()))
}

/// Task Scheduler starts it again after a failure.
#[cfg(not(unix))]
pub(super) fn again() -> Result<ExitCode> {
    Ok(ExitCode::FAILURE)
}

/// Asks the daemon on this home folder to restart; false when none runs.
#[cfg(unix)]
pub(super) fn restart(home: &Home) -> Result<bool> {
    if !running(home)? {
        return Ok(false);
    }
    let pid = fs::read_to_string(home.path(LOCK))?;
    let pid: libc::pid_t = pid.trim().parse().context("niumad.lock 里没有进程号")?;
    // SAFETY: `kill` only sends a signal; the lock says that the process lives.
    if unsafe { libc::kill(pid, libc::SIGUSR1) } != 0 {
        return Err(io::Error::last_os_error()).context("通知不了正在运行的 niumad");
    }
    Ok(true)
}

/// The lock a running daemon holds; none when another process has it.
pub(super) fn lock(home: &Home) -> Result<Option<File>> {
    let path = home.path(LOCK);
    let file = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&path)
        .with_context(|| format!("打不开 {}", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => {
            Err(error).with_context(|| format!("锁不住 {}", path.display()))
        }
    }
}

/// Whether a daemon runs on this home folder.
pub(super) fn running(home: &Home) -> Result<bool> {
    Ok(lock(home)?.is_none())
}

fn logging(home: &Home) -> Result<()> {
    let daily = DailyLog {
        dir: home.path("logs"),
        open: None,
    };
    let stderr = std::env::var_os(UNDER_LAUNCHD)
        .is_none()
        .then(|| tracing_subscriber::fmt::layer().with_writer(io::stderr));
    tracing_subscriber::registry()
        .with(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .with(stderr)
        .with(
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_writer(Mutex::new(daily)),
        )
        .try_init()
        .context("cannot set up logging")
}

/// `logs/niumad-<date>.log`, a new one each day; the last 14 days are kept.
struct DailyLog {
    dir: PathBuf,
    open: Option<(Date, File)>,
}

impl Write for DailyLog {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let today = ZonedDateTime::now().date();
        let file = match &mut self.open {
            Some((date, file)) if *date == today => file,
            open => {
                let path = self.dir.join(format!("{LOG_PREFIX}{today}.log"));
                let file = File::options().create(true).append(true).open(path)?;
                prune(&self.dir, today);
                &mut open.insert((today, file)).1
            }
        };
        file.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.open.as_mut().map_or(Ok(()), |(_, file)| file.flush())
    }
}

/// Deletes the logs of days before the kept ones. A failure is tried again
/// tomorrow.
fn prune(dir: &Path, today: Date) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let old = name
            .to_str()
            .and_then(|name| name.strip_prefix(LOG_PREFIX)?.strip_suffix(".log"))
            .and_then(|date| date.parse::<Date>().ok())
            .and_then(|date| date.until(today).ok())
            .is_some_and(|age| age.get_days() >= KEPT_DAYS);
        if old {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Keeps the Mac from idle sleep for as long as this process lives.
fn keep_awake() -> Option<Child> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let pid = std::process::id().to_string();
    let spawned = std::process::Command::new("/usr/bin/caffeinate")
        .args(["-i", "-w", &pid])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .spawn();
    spawned
        .inspect_err(|error| tracing::warn!("cannot keep the Mac awake: {error}"))
        .ok()
}
