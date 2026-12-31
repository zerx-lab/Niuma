//! Keeps the systemd service, and with it every run and build, within the
//! memory the rest of the machine leaves. When the machine runs out,
//! `systemd-oomd` kills the whole service with all its runs; at a limit of its
//! own the kernel kills one build. What else runs here, like virtual machines,
//! comes and goes, so the limit follows it.

use std::{fs, path::PathBuf, time::Duration};

use anyhow::{Context as _, Result, ensure};
use tokio::{process::Command, time::sleep};

const EVERY: Duration = Duration::from_secs(5);
/// Percent of the memory and of the swap that the service leaves free.
/// `systemd-oomd` acts once less than 10% of both is.
pub(crate) const KEEP: u64 = 15;
/// Once others leave less than this percent, the service gives some back.
const LOW: u64 = 12;
/// Enough for the daemon and its agents without builds.
const FLOOR: u64 = 2 << 30;
/// A smaller change of a limit is not worth a call.
const STEP: u64 = 128 << 20;

/// The memory of the machine, in bytes.
struct Host {
    total: u64,
    available: u64,
    swap_total: u64,
    swap_free: u64,
}

/// What the service uses, in bytes.
struct Own {
    /// Without the file cache, which the kernel takes back by itself.
    memory: u64,
    swap: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Limits {
    memory: u64,
    swap: u64,
}

fn limits(host: &Host, own: &Own) -> Limits {
    let percent = |total: u64, share: u64| total / 100 * share;
    let keep = percent(host.total, KEEP);
    let memory = if host.available >= keep {
        own.memory + (host.available - keep)
    } else {
        let missing = percent(host.total, LOW).saturating_sub(host.available);
        own.memory.saturating_sub(missing)
    };
    let swap = host
        .swap_free
        .saturating_sub(percent(host.swap_total, KEEP));
    Limits {
        memory: memory.max(FLOOR),
        swap: own.swap + swap,
    }
}

/// The systemd service this process is the main process of.
pub struct Guard {
    unit: String,
    cgroup: PathBuf,
    set: Option<Limits>,
    /// How many processes the kernel has killed at the limit.
    killed: u64,
}

impl Guard {
    /// None when `niumad` was not started by the user's systemd.
    pub fn new() -> Option<Self> {
        // Inherited by what the service starts, so it has to name this process.
        let main = std::env::var("SYSTEMD_EXEC_PID").ok()?;
        if main != std::process::id().to_string() {
            return None;
        }
        let own = fs::read_to_string("/proc/self/cgroup").ok()?;
        let path = own.lines().find_map(|line| line.strip_prefix("0::/"))?;
        let unit = path.rsplit('/').next()?;
        (path.contains("/user@") && unit.ends_with(".service")).then(|| Self {
            unit: unit.to_owned(),
            cgroup: PathBuf::from("/sys/fs/cgroup").join(path),
            set: None,
            killed: 0,
        })
    }

    /// Follows the machine for as long as the daemon runs.
    pub async fn run(mut self) {
        let mut working = true;
        loop {
            let result = self.adjust().await;
            if let Err(error) = &result
                && working
            {
                tracing::warn!("cannot limit the memory of the runs: {error:#}");
            }
            working = result.is_ok();
            sleep(EVERY).await;
        }
    }

    async fn adjust(&mut self) -> Result<()> {
        let host = host(&fs::read_to_string("/proc/meminfo")?)?;
        let killed = field(&self.read("memory.events")?, "oom_kill")?;
        if killed > self.killed {
            tracing::warn!(
                limit_mb = self.set.map(|set| set.memory >> 20),
                "the runs reached their memory limit: the kernel killed {} of their processes",
                killed - self.killed
            );
        }
        self.killed = killed;
        let wanted = limits(&host, &self.own()?);
        if self.set.is_some_and(|set| {
            set.memory.abs_diff(wanted.memory) < STEP && set.swap.abs_diff(wanted.swap) < STEP
        }) {
            return Ok(());
        }
        let output = Command::new("systemctl")
            .args(["--user", "set-property", "--runtime", &self.unit])
            .arg(format!("MemoryMax={}", wanted.memory))
            .arg(format!("MemorySwapMax={}", wanted.swap))
            .output()
            .await
            .context("cannot run systemctl")?;
        ensure!(
            output.status.success(),
            "systemctl: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
        if self.set.is_none() {
            tracing::info!(
                memory_mb = wanted.memory >> 20,
                swap_mb = wanted.swap >> 20,
                "the runs have a memory limit"
            );
        }
        self.set = Some(wanted);
        Ok(())
    }

    fn own(&self) -> Result<Own> {
        let stat = self.read("memory.stat")?;
        let cache = field(&stat, "inactive_file")?
            + field(&stat, "active_file")?
            + field(&stat, "slab_reclaimable")?;
        Ok(Own {
            memory: number(&self.read("memory.current")?)?.saturating_sub(cache),
            swap: number(&self.read("memory.swap.current")?)?,
        })
    }

    fn read(&self, file: &str) -> Result<String> {
        let path = self.cgroup.join(file);
        fs::read_to_string(&path).with_context(|| format!("cannot read {}", path.display()))
    }
}

fn host(meminfo: &str) -> Result<Host> {
    let bytes = |key| field(meminfo, key).map(|kib| kib * 1024);
    Ok(Host {
        total: bytes("MemTotal:")?,
        available: bytes("MemAvailable:")?,
        swap_total: bytes("SwapTotal:")?,
        swap_free: bytes("SwapFree:")?,
    })
}

/// The number after `key` at the start of a line.
fn field(text: &str, key: &str) -> Result<u64> {
    let value = text.lines().find_map(|line| {
        let mut words = line.split_ascii_whitespace();
        (words.next() == Some(key)).then(|| words.next()).flatten()
    });
    number(value.with_context(|| format!("no `{key}`"))?)
}

fn number(text: &str) -> Result<u64> {
    text.trim()
        .parse()
        .with_context(|| format!("not a number: {text}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1_000_000_000;

    fn machine(available: u64, swap_free: u64) -> Host {
        Host {
            total: 100 * GB,
            available: available * GB,
            swap_total: 100 * GB,
            swap_free: swap_free * GB,
        }
    }

    fn uses(memory: u64, swap: u64) -> Own {
        Own {
            memory: memory * GB,
            swap: swap * GB,
        }
    }

    #[test]
    fn at_its_limit_the_service_leaves_the_machine_its_share() {
        let set = limits(&machine(60, 50), &uses(10, 5));
        assert_eq!((set.memory, set.swap), (55 * GB, 40 * GB));
        // The limit does not move while the service itself grows into it.
        let grown = limits(&machine(15, 15), &uses(55, 40));
        assert_eq!(grown, set);
    }

    #[test]
    fn others_that_grow_first_stop_the_service_and_then_shrink_it() {
        // Between the marks it keeps what it has.
        let held = limits(&machine(13, 5), &uses(20, 3));
        assert_eq!((held.memory, held.swap), (20 * GB, 3 * GB));
        let less = limits(&machine(9, 5), &uses(20, 3));
        assert_eq!((less.memory, less.swap), (17 * GB, 3 * GB));
        // The daemon and its agents always fit.
        assert_eq!(limits(&machine(0, 0), &uses(4, 0)).memory, FLOOR);
    }

    #[test]
    fn a_machine_without_swap_has_a_limit_too() {
        let host = host(
            "MemTotal:       32619916 kB\nMemFree:  1 kB\nMemAvailable:   13815184 kB\n\
             SwapTotal:             0 kB\nSwapFree:              0 kB\n",
        )
        .unwrap();
        let set = limits(&host, &uses(0, 0));
        assert_eq!(set.swap, 0);
        assert!(set.memory > 8 * GB && set.memory < 10 * GB, "{set:?}");
    }
}
