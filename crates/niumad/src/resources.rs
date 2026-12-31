//! What this machine can take: its load, how many runs fit, and the disk the
//! runs leave behind. Ported from Noop's `resources.ts`. Everything here is
//! plain code: no agent decides what to delete.

use std::{
    fs, io,
    num::NonZero,
    path::{Path, PathBuf},
    process::Command,
    sync::{Mutex, MutexGuard, PoisonError},
    thread,
    time::{Duration, Instant},
};

use anyhow::Result;
use jiff::{SignedDuration, Timestamp};
use niuma_core::{HostLoad, ResourceSettings, Settings, store::Store};
use sysinfo::{DiskRefreshKind, Disks, MINIMUM_CPU_UPDATE_INTERVAL, System};

use crate::{ctx::Ctx, home::Home, memory, run::workspace::branch_name};

/// A reading is good for this long, so that one pass sees one load.
const SAMPLE_FOR: Duration = Duration::from_secs(2);
/// The owner uses the machine when the last input is younger than this.
const OWNER_IDLE: Duration = Duration::from_secs(10 * 60);
/// Load per core above which an owner at the machine gets no more runs.
const OWNER_MAX_LOAD: f64 = 4.0;
/// A run this new has not taken its memory yet.
const SETTLE: Duration = Duration::from_secs(15 * 60);
/// Memory set aside for such a run.
const SETTLE_RESERVE_GB: f64 = 4.0;
/// Memory one build job may take: a compiler on a large crate, or a linker.
const JOB_GB: f64 = 1.5;
const CLEAN_EVERY: SignedDuration = SignedDuration::from_mins(30);
/// A closed task's workspace stays this long.
const KEEP_CLOSED: SignedDuration = SignedDuration::from_hours(24);
/// Longer when it holds files that are in no checkout.
const KEEP_FILES: SignedDuration = SignedDuration::from_hours(3 * 24);
const KEEP_LOGS: SignedDuration = SignedDuration::from_hours(14 * 24);
/// Free space of a disk that cannot be found: nothing is held back for it.
const UNKNOWN_DISK_GB: f64 = 1e6;

/// One reading of the machine.
#[derive(Clone, Copy, Debug)]
pub struct Sample {
    pub load: HostLoad,
    pub mem_total_gb: f64,
    /// One-minute load average per core.
    pub load_ratio: f64,
}

/// Decides how much runs here, and keeps the disk from filling up.
pub struct Governor {
    home: PathBuf,
    state: Mutex<State>,
}

struct State {
    system: Option<System>,
    disks: Option<Disks>,
    cpu_read: Instant,
    cpu: Option<f64>,
    /// The last keyboard or pointer input that was seen.
    input: Option<Instant>,
    sample: Option<(Instant, Sample)>,
    /// A reading that replaces the machine's, for tests.
    fixed: Option<Sample>,
    /// When runs started, while they are settling.
    starts: Vec<Instant>,
    cleaned: Option<Timestamp>,
}

impl Governor {
    pub fn new(home: &Home) -> Self {
        let mut system = System::new().ok();
        if let Some(system) = &mut system {
            // CPU use is the difference of two readings.
            system.refresh_cpu_usage();
        }
        Self {
            home: home.path(""),
            state: Mutex::new(State {
                system,
                disks: disks(),
                cpu_read: Instant::now(),
                cpu: None,
                input: None,
                sample: None,
                fixed: None,
                starts: Vec::new(),
                cleaned: None,
            }),
        }
    }

    pub fn sample(&self) -> HostLoad {
        self.measure().load
    }

    /// Fixes the reading, so that a test does not depend on its machine.
    #[cfg(test)]
    pub fn set_load(&self, load: HostLoad) {
        self.lock().fixed = Some(Sample {
            load,
            mem_total_gb: 1024.0,
            load_ratio: 0.0,
        });
    }

    /// How many runs may be under way on `host`, `running` of them now.
    pub fn slots(&self, settings: &Settings, host: &str, running: usize) -> usize {
        let sample = self.measure();
        let configured = settings.hosts.get(host).and_then(|host| host.max_parallel);
        let settling = self.settling();
        slots_for(&sample, &settings.resources, configured, running, settling)
    }

    /// The most runs `host` takes when nothing is in the way.
    pub fn max_parallel(&self, settings: &Settings, host: &str) -> u32 {
        settings
            .hosts
            .get(host)
            .and_then(|host| host.max_parallel)
            .unwrap_or_else(|| {
                share(&self.measure(), &settings.resources, 3)
                    .try_into()
                    .unwrap_or(u32::MAX)
            })
    }

    /// Whether a heavy task (benchmarks, full builds) may start now.
    pub fn heavy_fits(&self, settings: &Settings, running: usize) -> bool {
        let load = self.sample();
        load.cpu < settings.resources.heavy_max_load && load.mem_free_pct > 25.0 && running < 2
    }

    /// The build jobs of a run that starts now, as the variables its builds
    /// read. Call it once for each start.
    pub fn build_env(&self, running: usize, heavy: bool) -> Vec<(String, String)> {
        let sample = self.measure();
        {
            let mut state = self.lock();
            state.starts.retain(|at| at.elapsed() < SETTLE);
            state.starts.push(Instant::now());
        }
        // As for `settling`: elsewhere a build that is too large swaps.
        let fit = if cfg!(target_os = "linux") {
            jobs_in_memory(&sample)
        } else {
            usize::MAX
        };
        let jobs = jobs(&sample.load, running, heavy, fit);
        let flags = format!("-j{jobs}");
        let count = jobs.to_string();
        [
            ("CARGO_BUILD_JOBS", count.clone()),
            ("RUST_TEST_THREADS", count.clone()),
            ("NEXTEST_TEST_THREADS", count.clone()),
            ("CMAKE_BUILD_PARALLEL_LEVEL", count.clone()),
            ("GOMAXPROCS", count),
            ("MAKEFLAGS", flags),
            ("UV_THREADPOOL_SIZE", jobs.min(8).to_string()),
        ]
        .map(|(key, value)| (key.to_owned(), value))
        .into()
    }

    /// Removes the workspaces whose time is over, at most every half hour, and
    /// once disk space is short also old logs and build outputs. Only what is
    /// under `work/` and `logs/` of Niuma's own folder is ever deleted, and
    /// what a workspace left in the owner's repository.
    pub async fn clean(&self, ctx: &Ctx) -> Result<()> {
        let limit = ctx.settings().resources.disk_min_gb;
        let short = self.sample().disk_free_gb < limit;
        let now = ctx.now();
        let fixed = {
            let mut state = self.lock();
            if state
                .cleaned
                .is_some_and(|at| now.duration_since(at) < CLEAN_EVERY)
            {
                return Ok(());
            }
            state.cleaned = Some(now);
            state.fixed
        };
        let work = ctx.home.path("work");
        let logs = ctx.home.path("logs");
        let running = ctx.runs.running();
        let closed = closed_workspaces(ctx.store(), &work, &running, now);
        let home = self.home.clone();
        tokio::task::spawn_blocking(move || {
            let enough = || {
                let free = fixed.map_or_else(
                    || disks().map_or(UNKNOWN_DISK_GB, |mut disks| free_gb(&mut disks, &home)),
                    |sample| sample.load.disk_free_gb,
                );
                free >= limit
            };
            for (folder, closed) in closed {
                if kept_until(&folder, closed).is_some_and(|until| now > until) {
                    remove_work(&folder);
                }
            }
            if !short {
                return;
            }
            remove_old_files(&logs, now - KEEP_LOGS);
            if !enough() {
                remove_build_outputs(&work, &running, enough);
            }
        })
        .await?;
        Ok(())
    }

    fn measure(&self) -> Sample {
        let mut state = self.lock();
        if let Some(fixed) = state.fixed {
            return fixed;
        }
        if let Some((at, sample)) = state.sample
            && at.elapsed() < SAMPLE_FOR
        {
            return sample;
        }
        let sample = state.read(&self.home);
        state.sample = Some((Instant::now(), sample));
        sample
    }

    /// The new runs whose memory is still to come. Only Linux counts them: it
    /// kills whole runs when memory is gone, where other systems swap.
    fn settling(&self) -> usize {
        if !cfg!(target_os = "linux") {
            return 0;
        }
        let mut state = self.lock();
        state.starts.retain(|at| at.elapsed() < SETTLE);
        state.starts.len()
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl State {
    fn read(&mut self, home: &Path) -> Sample {
        let cores = thread::available_parallelism().map_or(1, NonZero::get);
        let load_ratio = System::load_average().map_or(0.0, |load| load.one) / cores as f64;
        let (mut total, mut free) = (0, 0);
        if let Some(system) = &mut self.system {
            if self.cpu_read.elapsed() >= MINIMUM_CPU_UPDATE_INTERVAL {
                system.refresh_cpu_usage();
                self.cpu_read = Instant::now();
                self.cpu = Some(f64::from(system.global_cpu_usage()) / 100.0);
            }
            system.refresh_memory();
            total = system.total_memory();
            // macOS keeps file caches and purgeable memory that it gives up at
            // once; what is not used is what is free.
            free = if cfg!(target_os = "macos") {
                total.saturating_sub(system.used_memory())
            } else {
                system.available_memory()
            };
        }
        if let Some(idle) = owner_idle() {
            self.input = Instant::now().checked_sub(idle);
        }
        Sample {
            load: HostLoad {
                cores: cores.try_into().unwrap_or(u32::MAX),
                cpu: self.cpu.unwrap_or(load_ratio).clamp(0.0, 1.0),
                mem_free_pct: if total == 0 {
                    100.0
                } else {
                    free as f64 * 100.0 / total as f64
                },
                disk_free_gb: self
                    .disks
                    .as_mut()
                    .map_or(UNKNOWN_DISK_GB, |disks| free_gb(disks, home)),
                owner_active: self.input.is_some_and(|at| at.elapsed() < OWNER_IDLE),
            },
            mem_total_gb: total as f64 / 1e9,
            load_ratio,
        }
    }
}

fn disks() -> Option<Disks> {
    Disks::new_with_refreshed_list_specifics(DiskRefreshKind::nothing().with_storage()).ok()
}

/// Free space of the disk that holds `path`.
fn free_gb(disks: &mut Disks, path: &Path) -> f64 {
    disks
        .iter_mut()
        .filter(|disk| path.starts_with(disk.mount_point()))
        .max_by_key(|disk| disk.mount_point().as_os_str().len())
        .map_or(UNKNOWN_DISK_GB, |disk| {
            disk.refresh_specifics(DiskRefreshKind::nothing().with_storage());
            disk.available_space() as f64 / 1e9
        })
}

/// How long ago the owner touched the keyboard or pointer; none where that
/// cannot be read.
fn owner_idle() -> Option<Duration> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let output = Command::new("/usr/sbin/ioreg")
        .args(["-c", "IOHIDSystem", "-d", "4", "-r", "-k", "HIDIdleTime"])
        .output()
        .ok()?;
    let output = String::from_utf8_lossy(&output.stdout);
    let (_, after) = output.split_once("\"HIDIdleTime\" = ")?;
    let digits = after.split(|c: char| !c.is_ascii_digit()).next()?;
    digits.parse().ok().map(Duration::from_nanos)
}

/// The runs that fit by cores and memory, with `divisor` cores to a run.
fn share(sample: &Sample, resources: &ResourceSettings, divisor: usize) -> usize {
    // A build takes gigabytes: many cores with little memory must not start
    // more runs than fit.
    let fits = if sample.mem_total_gb > 0.0 && resources.mem_per_agent_gb > 0.0 {
        (sample.mem_total_gb / resources.mem_per_agent_gb) as usize
    } else {
        usize::MAX
    };
    (sample.load.cores as usize / divisor).min(fits).max(2)
}

/// [`Governor::slots`] for one reading: `settling` of the `running` runs have
/// not taken their memory yet.
fn slots_for(
    sample: &Sample,
    resources: &ResourceSettings,
    configured: Option<u32>,
    running: usize,
    settling: usize,
) -> usize {
    let load = &sample.load;
    let mut max = configured.map_or_else(|| share(sample, resources, 3), |max| max as usize);
    if max == 0 {
        return 0;
    }
    if load.owner_active {
        max = max.min(
            resources
                .owner_parallel
                .map_or_else(|| share(sample, resources, 2), |max| max as usize),
        );
        if sample.load_ratio > OWNER_MAX_LOAD {
            return running.min(max);
        }
    }
    if load.mem_free_pct < resources.mem_min_pct || load.disk_free_gb < resources.disk_hard_min_gb {
        return running.min(1);
    }
    // Runs that start together each see the memory the others are about to
    // fill.
    let reserved = if sample.mem_total_gb > 0.0 {
        settling.min(running) as f64 * SETTLE_RESERVE_GB * 100.0 / sample.mem_total_gb
    } else {
        0.0
    };
    // Low memory, or a busy CPU: keep what runs and add nothing, or less.
    if load.mem_free_pct - reserved < resources.mem_low_pct {
        running.min(max).max(1)
    } else if load.cpu > resources.load_high {
        running.min(max.saturating_sub(1)).max(1)
    } else if load.cpu > resources.load_mid {
        max.div_ceil(2).max(1)
    } else {
        max
    }
}

/// Build jobs of one run: a share of the idle cores, all of them for a heavy
/// one, and of the `fit` jobs there is memory for.
fn jobs(load: &HostLoad, running: usize, heavy: bool, fit: usize) -> usize {
    let idle = ((f64::from(load.cores) * (1.0 - load.cpu.min(0.95))) as usize).max(1);
    let running = running.max(1);
    let cores = if heavy { idle.max(2) } else { idle / running };
    cores.min(fit / running).max(1)
}

/// The build jobs that fit into the memory the service may still take.
fn jobs_in_memory(sample: &Sample) -> usize {
    if sample.mem_total_gb <= 0.0 {
        return usize::MAX;
    }
    let spare = (sample.load.mem_free_pct - memory::KEEP as f64).max(0.0);
    (sample.mem_total_gb * spare / 100.0 / JOB_GB) as usize
}

/// Removes the workspace of the closed task `task` on this machine. False when
/// there is none, or it is kept: the task runs, or something in it is nowhere
/// else.
pub async fn remove_workspace(ctx: &Ctx, task: &str) -> bool {
    let closed = ctx
        .store()
        .task(task)
        .ok()
        .flatten()
        .is_some_and(|task| task.state.closed());
    if !closed || ctx.runs.running().iter().any(|id| id == task) {
        return false;
    }
    let folder = ctx.home.path("work").join(task);
    tokio::task::spawn_blocking(move || {
        folder.symlink_metadata().is_ok_and(|data| data.is_dir())
            && holds(&folder) == Holds::Nothing
            && remove_work(&folder)
    })
    .await
    .unwrap_or(false)
}

/// The folders in `work`. A link is not one: it leads out of Niuma's folder.
fn folders(work: &Path) -> impl Iterator<Item = (String, PathBuf)> {
    fs::read_dir(work)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| Some((entry.file_name().into_string().ok()?, entry.path())))
}

/// The workspaces of tasks closed for more than a day, with when they closed.
fn closed_workspaces(
    store: &Store,
    work: &Path,
    running: &[String],
    now: Timestamp,
) -> Vec<(PathBuf, Timestamp)> {
    folders(work)
        .filter(|(id, _)| !running.contains(id))
        .filter_map(|(id, folder)| {
            let task = store.task(&id).ok()??;
            let closed = task.meta.finished.unwrap_or(task.meta.updated);
            (task.state.closed() && now.duration_since(closed) > KEEP_CLOSED)
                .then_some((folder, closed))
        })
        .collect()
}

/// Until when the workspace of a task that closed at `closed` stays; none when
/// something in it is nowhere else.
pub(crate) fn kept_until(folder: &Path, closed: Timestamp) -> Option<Timestamp> {
    match holds(folder) {
        Holds::Nothing => Some(closed + KEEP_CLOSED),
        Holds::Files => Some(closed + KEEP_FILES),
        Holds::Work => None,
    }
}

/// What deleting a workspace would lose.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Holds {
    Nothing,
    /// Files in no checkout.
    Files,
    /// Changes or commits no remote has, or git could not tell.
    Work,
}

/// The git checkouts and build outputs of a workspace.
#[derive(Default)]
struct Tree {
    checkouts: Vec<PathBuf>,
    outputs: Vec<PathBuf>,
    loose_files: bool,
}

fn scan(folder: &Path, mut in_checkout: bool, tree: &mut Tree) -> io::Result<()> {
    if folder.join(".git").symlink_metadata().is_ok() {
        tree.checkouts.push(folder.to_owned());
        in_checkout = true;
    }
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let name = entry.file_name();
        if !entry.file_type()?.is_dir() {
            tree.loose_files |= !in_checkout && name != ".DS_Store";
        } else if name == "target" || name == "node_modules" {
            tree.outputs.push(entry.path());
        } else if name != ".git" {
            scan(&entry.path(), in_checkout, tree)?;
        }
    }
    Ok(())
}

fn holds(folder: &Path) -> Holds {
    let mut tree = Tree::default();
    if scan(folder, false, &mut tree).is_err() || tree.checkouts.iter().any(|path| has_work(path)) {
        Holds::Work
    } else if tree.loose_files {
        Holds::Files
    } else {
        Holds::Nothing
    }
}

/// Whether a checkout has changes or commits that would be lost with it.
fn has_work(checkout: &Path) -> bool {
    // A linked worktree's branches and stashes stay in its repository.
    let refs: &[&str] = if checkout.join(".git").is_dir() {
        &["HEAD", "--branches", "refs/stash"]
    } else {
        &["HEAD"]
    };
    let mut unpushed = vec!["rev-list", "--max-count=1", "--ignore-missing"];
    unpushed.extend_from_slice(refs);
    unpushed.extend(["--not", "--remotes"]);
    let clean = |args: &[&str]| git(checkout, args).is_some_and(|out| out.is_empty());
    !(clean(&["status", "--porcelain", "--untracked-files=normal"]) && clean(&unpushed))
}

/// What `git` printed; none when it failed.
pub(crate) fn git(folder: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let output = Command::new("git")
        // The checkout's settings are an agent's: they must not run a program.
        // Without the locks it is not in the way of the agent's own git.
        .args(["--no-optional-locks", "-c", "core.fsmonitor=false", "-C"])
        .arg(folder)
        .args(args)
        .output()
        .ok()?;
    output.status.success().then_some(output.stdout)
}

/// Removes the workspace `folder`, which holds nothing that is nowhere else.
/// A worktree also goes from the owner's repository, with the branch that was
/// made for the task; one of another name is not Niuma's to delete.
fn remove_work(folder: &Path) -> bool {
    let repo = folder.join("repo");
    let text = |args: &[&str]| {
        let out = git(&repo, args)?;
        Some(String::from_utf8(out).ok()?.trim_end().to_owned())
    };
    let linked = repo.join(".git").is_file();
    let owner = linked
        .then(|| text(&["rev-parse", "--path-format=absolute", "--git-common-dir"]))
        .flatten()
        .map(PathBuf::from);
    let branch = linked
        .then(|| text(&["symbolic-ref", "--quiet", "--short", "HEAD"]))
        .flatten();
    if !remove(folder) {
        return false;
    }
    let Some(owner) = owner else {
        return true;
    };
    git(&owner, &["worktree", "prune"]);
    let own = folder
        .file_name()
        .and_then(|id| id.to_str())
        .map(|id| branch_name(id, ""));
    if let (Some(branch), Some(own)) = (branch, own)
        && branch
            .strip_prefix(&own)
            .is_some_and(|slug| slug.is_empty() || slug.starts_with('-'))
    {
        git(&owner, &["branch", "--quiet", "-D", &branch]);
    }
    true
}

fn remove(folder: &Path) -> bool {
    match fs::remove_dir_all(folder) {
        Ok(()) => {
            tracing::info!("removed {}", folder.display());
            true
        }
        Err(error) => {
            tracing::warn!("cannot remove {}: {error}", folder.display());
            false
        }
    }
}

fn modified(path: &Path) -> Option<Timestamp> {
    let time = path.symlink_metadata().ok()?.modified().ok()?;
    Timestamp::try_from(time).ok()
}

fn remove_old_files(folder: &Path, before: Timestamp) {
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if kind.is_dir() {
            remove_old_files(&path, before);
        } else if kind.is_file()
            && modified(&path).is_some_and(|at| at < before)
            && let Err(error) = fs::remove_file(&path)
        {
            tracing::warn!("cannot remove {}: {error}", path.display());
        }
    }
}

/// Removes `target/` and `node_modules/` that git ignores, from the workspaces
/// no run uses, the longest untouched first, until there is room.
fn remove_build_outputs(work: &Path, running: &[String], enough: impl Fn() -> bool) {
    let mut idle: Vec<_> = folders(work)
        .filter(|(id, _)| !running.contains(id))
        .map(|(_, folder)| {
            let touched = ["", ".git/index", ".git/HEAD"]
                .iter()
                .filter_map(|file| modified(&folder.join(file)))
                .max();
            (touched, folder)
        })
        .collect();
    idle.sort();
    for (_, folder) in idle {
        let mut tree = Tree::default();
        if let Err(error) = scan(&folder, false, &mut tree) {
            tracing::warn!("cannot read {}: {error}", folder.display());
        }
        for output in tree.outputs {
            let (Some(parent), Some(name)) =
                (output.parent(), output.file_name().and_then(|n| n.to_str()))
            else {
                continue;
            };
            if git(parent, &["check-ignore", "-q", name]).is_some() {
                remove(&output);
            }
        }
        if enough() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{fs::FileTimes, time::SystemTime};

    use niuma_core::{Task, TaskState};
    use serde_json::json;

    use super::*;
    use crate::testing;

    fn sample() -> Sample {
        Sample {
            load: HostLoad {
                cores: 12,
                cpu: 0.1,
                mem_free_pct: 60.0,
                disk_free_gb: 200.0,
                owner_active: false,
            },
            mem_total_gb: 64.0,
            load_ratio: 0.5,
        }
    }

    fn with(change: impl FnOnce(&mut Sample)) -> Sample {
        let mut sample = sample();
        change(&mut sample);
        sample
    }

    #[test]
    fn each_rule_limits_the_slots() {
        let resources = ResourceSettings::default();
        let slots = |sample: Sample, configured, running, settling| {
            slots_for(&sample, &resources, configured, running, settling)
        };

        // A third of the cores, within memory, unless the host says.
        assert_eq!(slots(sample(), None, 0, 0), 4);
        assert_eq!(slots(with(|s| s.mem_total_gb = 16.0), None, 0, 0), 2);
        assert_eq!(slots(sample(), Some(8), 0, 0), 8);
        assert_eq!(slots(sample(), Some(0), 3, 0), 0);

        // The owner is at the machine.
        let owner = with(|s| s.load.owner_active = true);
        assert_eq!(slots(owner, Some(20), 0, 0), 6);
        let swamped = with(|s| {
            s.load.owner_active = true;
            s.load_ratio = 5.0;
        });
        assert_eq!(slots(swamped, Some(20), 2, 0), 2);

        // Almost no memory or disk: at most one.
        let memory = with(|s| s.load.mem_free_pct = 5.0);
        assert_eq!(slots(memory, None, 3, 0), 1);
        assert_eq!(slots(memory, None, 0, 0), 0);
        let disk = with(|s| s.load.disk_free_gb = 3.0);
        assert_eq!(slots(disk, None, 3, 0), 1);

        // Low memory: what runs, nothing more.
        let low = with(|s| s.load.mem_free_pct = 15.0);
        assert_eq!(slots(low, None, 0, 0), 1);
        assert_eq!(slots(low, None, 6, 0), 4);
        // Memory set aside for new runs counts as taken.
        let settling = with(|s| {
            s.mem_total_gb = 32.0;
            s.load.mem_free_pct = 40.0;
        });
        assert_eq!(slots(settling, Some(8), 2, 2), 2);
        assert_eq!(slots(settling, Some(8), 2, 0), 8);

        // A busy CPU.
        let full = with(|s| s.load.cpu = 0.95);
        assert_eq!(slots(full, None, 5, 0), 3);
        assert_eq!(slots(full, None, 0, 0), 1);
        let busy = with(|s| s.load.cpu = 0.8);
        assert_eq!(slots(busy, None, 4, 0), 2);
    }

    #[test]
    fn build_jobs_fit_the_memory_as_well_as_the_cores() {
        // zero-pc, whose memory ran out: many cores, 42% of 33 GB free.
        let many_cores = with(|s| {
            s.load.cores = 32;
            s.load.cpu = 0.0;
            s.load.mem_free_pct = 42.0;
            s.mem_total_gb = 33.0;
        });
        let fit = jobs_in_memory(&many_cores);
        assert_eq!(jobs(&many_cores.load, 1, false, fit), 5);
        assert_eq!(jobs(&many_cores.load, 2, false, fit), 2);
        assert_eq!(jobs(&many_cores.load, 1, true, fit), 5);

        // With enough memory the cores decide, and one job always runs.
        let large = with(|s| s.mem_total_gb = 1024.0);
        assert_eq!(jobs(&large.load, 2, false, jobs_in_memory(&large)), 5);
        let full = with(|s| s.load.mem_free_pct = 5.0);
        assert_eq!(jobs(&full.load, 1, false, jobs_in_memory(&full)), 1);
    }

    /// `git` in `folder`, apart from the settings of whoever runs the test.
    fn run_git(folder: &Path, args: &[&str]) {
        let status = Command::new("git")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.com",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.excludesFile=/dev/null",
                "-C",
            ])
            .arg(folder)
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    /// A checkout with one commit that its remote has.
    fn checkout(ctx: &Ctx, id: &str) -> PathBuf {
        let folder = &ctx.home.path("work").join(id);
        let remote = ctx.home.path(&format!("remote-{id}"));
        fs::create_dir_all(&remote).unwrap();
        run_git(&remote, &["init", "-q", "--bare"]);
        fs::create_dir_all(folder).unwrap();
        run_git(folder, &["init", "-q", "-b", "main"]);
        fs::write(folder.join(".gitignore"), "target/\n").unwrap();
        run_git(folder, &["add", "."]);
        run_git(folder, &["commit", "-q", "-m", "first"]);
        run_git(
            folder,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        run_git(folder, &["push", "-q", "origin", "main"]);
        folder.clone()
    }

    fn put(ctx: &Ctx, id: &str, state: TaskState, finished: Timestamp) {
        let mut task: Task = serde_json::from_value(json!({
            "state": "inbox",
            "id": id,
            "title": "t",
            "member": "lead",
            "source": "owner",
            "created": finished,
            "updated": finished,
        }))
        .unwrap();
        task.state = state;
        task.meta.finished = state.closed().then_some(finished);
        ctx.store().put_task(&task).unwrap();
    }

    fn log_of_age(folder: &Path, name: &str, now: Timestamp, age: SignedDuration) -> PathBuf {
        let path = folder.join(name);
        fs::create_dir_all(folder).unwrap();
        let file = fs::File::create(&path).unwrap();
        let at = SystemTime::try_from(now - age).unwrap();
        file.set_times(FileTimes::new().set_modified(at)).unwrap();
        path
    }

    #[tokio::test]
    async fn cleaning_keeps_what_is_nowhere_else() {
        let hub = testing::Hub::start().await;
        let ctx = testing::ctx(&hub, "mac", true).await;
        let now: Timestamp = "2026-12-30T12:00:00Z".parse().unwrap();
        ctx.set_now(now);
        ctx.governor.set_load(HostLoad {
            disk_free_gb: 1.0,
            ..sample().load
        });
        let closed = now - SignedDuration::from_hours(48);

        put(&ctx, "T-0001", TaskState::Done, closed);
        let pushed = checkout(&ctx, "T-0001");

        put(&ctx, "T-0002", TaskState::Done, closed);
        let unpushed = checkout(&ctx, "T-0002");
        run_git(
            &unpushed,
            &["commit", "-q", "--allow-empty", "-m", "second"],
        );

        put(&ctx, "T-0003", TaskState::Inbox, closed);
        let open = checkout(&ctx, "T-0003");
        fs::create_dir_all(open.join("target")).unwrap();
        fs::write(open.join("target/out"), "x").unwrap();

        put(&ctx, "T-0004", TaskState::Done, closed);
        let changed = checkout(&ctx, "T-0004");
        fs::write(changed.join("notes.txt"), "x").unwrap();

        let logs = ctx.home.path("logs");
        let old = log_of_age(&logs, "old.log", now, SignedDuration::from_hours(20 * 24));
        let new = log_of_age(&logs, "new.log", now, SignedDuration::from_hours(24));

        ctx.governor.clean(&ctx).await.unwrap();

        assert!(!pushed.exists());
        assert!(unpushed.exists());
        assert!(changed.join("notes.txt").exists());
        assert!(open.join(".gitignore").exists());
        assert!(!open.join("target").exists());
        assert!(!old.exists());
        assert!(new.exists());
    }

    #[tokio::test]
    async fn a_closed_workspace_goes_with_room_left_and_leaves_no_trace() {
        let hub = testing::Hub::start().await;
        let ctx = testing::ctx(&hub, "mac", true).await;
        let now: Timestamp = "2026-12-30T12:00:00Z".parse().unwrap();
        ctx.set_now(now);
        ctx.governor.set_load(sample().load);

        let owner = checkout(&ctx, "owner");
        let work = ctx.home.path("work");
        let linked = |id: &str, branch: &str, hours: i64| {
            put(
                &ctx,
                id,
                TaskState::Done,
                now - SignedDuration::from_hours(hours),
            );
            let repo = work.join(id).join("repo");
            let target = repo.to_str().unwrap();
            run_git(&owner, &["worktree", "add", "-q", "-b", branch, target]);
            repo
        };
        let over = linked("T-0001", "niuma/t-0001-fix", 25);
        let named = linked("T-0002", "fix/by-hand", 25);
        let fresh = linked("T-0003", "niuma/t-0003", 23);
        let ahead = linked("T-0004", "niuma/t-0004", 48);
        run_git(&ahead, &["commit", "-q", "--allow-empty", "-m", "second"]);
        put(&ctx, "T-0005", TaskState::Inbox, now);
        let open = checkout(&ctx, "T-0005");
        fs::create_dir_all(open.join("target")).unwrap();

        ctx.governor.clean(&ctx).await.unwrap();

        assert!(!over.exists() && !named.exists());
        assert!(fresh.exists() && ahead.exists());
        // Build outputs wait until the disk is short.
        assert!(open.join("target").exists());
        let list = |args: &[&str]| String::from_utf8(git(&owner, args).unwrap()).unwrap();
        assert_eq!(
            list(&["branch", "--format=%(refname:short)"]),
            "fix/by-hand\nmain\nniuma/t-0003\nniuma/t-0004\n"
        );
        let worktrees = list(&["worktree", "list", "--porcelain"]);
        assert_eq!(worktrees.matches("worktree ").count(), 3, "{worktrees}");
    }
}
