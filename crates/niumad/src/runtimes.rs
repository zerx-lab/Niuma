//! The runtimes with the owner's settings applied: which of them a task uses,
//! which are installed here and how one is started. Also what each one told
//! about itself in its last session.

use std::{
    collections::BTreeMap,
    fs, io,
    path::Path,
    sync::{Mutex, PoisonError},
};

use anyhow::{Context as _, Result, ensure};
use niuma_acp::catalog::{self, Launch, RUNTIMES};
use niuma_core::{HostView, Project, RuntimeView, Settings, Task};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::ctx::Ctx;

/// The runtimes `task` may use, the preferred first: the one pinned on it, or
/// its project's and then its member's (the owner's order for a member without
/// one), or every built-in one.
pub fn order_for(settings: &Settings, projects: &[Project], task: &Task) -> Vec<String> {
    let mut order: Vec<&str> = match &task.meta.runtime {
        Some(pinned) => vec![pinned.as_str()],
        None => {
            let project = task
                .meta
                .project
                .as_ref()
                .and_then(|slug| projects.iter().find(|project| project.slug == *slug));
            project
                .into_iter()
                .flat_map(|project| &project.runtimes)
                .chain(member_order(settings, &task.meta.member))
                .map(String::as_str)
                .collect()
        }
    };
    if order.is_empty() {
        order = RUNTIMES.iter().map(|runtime| runtime.id).collect();
    }
    let mut kept: Vec<String> = Vec::with_capacity(order.len());
    for id in order {
        if !disabled(settings, id) && !kept.iter().any(|seen| seen == id) {
            kept.push(id.to_owned());
        }
    }
    kept
}

/// The member's own runtimes, else the owner's order.
fn member_order<'a>(settings: &'a Settings, member: &str) -> &'a [String] {
    settings
        .members
        .get(member)
        .map(|member| &member.runtimes)
        .filter(|runtimes| !runtimes.is_empty())
        .unwrap_or(&settings.runtime_order)
}

fn disabled(settings: &Settings, id: &str) -> bool {
    settings
        .runtimes
        .get(id)
        .is_some_and(|runtime| runtime.disabled)
}

/// The model and thinking level `task` asks of `runtime`: those picked for it,
/// else its member's; none leaves the runtime's default.
pub fn choice_for(
    settings: &Settings,
    task: &Task,
    runtime: &str,
    installed: &[String],
) -> (Option<String>, Option<String>) {
    let meta = &task.meta;
    let installed = installed.iter().map(String::as_str);
    let (model, effort) = settings.choice_for(&meta.member, runtime, installed);
    let picked = |pin: &Option<String>, usual: Option<&str>| {
        pin.clone().or_else(|| usual.map(str::to_owned))
    };
    (
        picked(&meta.model_pin, model),
        picked(&meta.effort_pin, effort),
    )
}

/// The name the owner sees.
pub fn name(settings: &Settings, id: &str) -> String {
    settings
        .runtimes
        .get(id)
        .and_then(|runtime| runtime.name.clone())
        .unwrap_or_else(|| {
            catalog::runtime(id)
                .map_or(id, |runtime| runtime.name)
                .to_owned()
        })
}

/// The built-in ids, then the owner's own.
fn ids(settings: &Settings) -> impl Iterator<Item = &str> {
    let own = settings
        .runtimes
        .keys()
        .map(String::as_str)
        .filter(|id| catalog::runtime(id).is_none());
    RUNTIMES.iter().map(|runtime| runtime.id).chain(own)
}

/// The runtimes that can be started on this machine.
pub fn available(ctx: &Ctx) -> Vec<String> {
    let settings = ctx.settings();
    ids(&settings)
        .filter(|id| installed(&settings, id))
        .map(str::to_owned)
        .collect()
}

fn installed(settings: &Settings, id: &str) -> bool {
    if disabled(settings, id) {
        return false;
    }
    match settings
        .runtimes
        .get(id)
        .and_then(|runtime| runtime.command.as_ref())
    {
        Some(command) => command
            .first()
            .is_some_and(|program| catalog::locate(program).is_some()),
        None => catalog::runtime(id).is_some_and(|runtime| catalog::installed(runtime).is_some()),
    }
}

/// How to start the runtime `id`: its built-in or the owner's command, with the
/// environment of the settings. An adapter is installed first when needed.
pub async fn launch(ctx: &Ctx, id: &str) -> Result<Launch> {
    let settings = ctx.settings();
    ensure!(!disabled(&settings, id), "the runtime `{id}` is turned off");
    let own = settings.runtimes.get(id);
    let command = own.and_then(|runtime| runtime.command.as_deref());
    let mut launch = match catalog::runtime(id) {
        Some(runtime) => catalog::launch(runtime, command, &ctx.home.path("tools")).await?,
        None => {
            let command = command.with_context(|| format!("the runtime `{id}` has no command"))?;
            catalog::custom_launch(&name(&settings, id), command)?
        }
    };
    for (key, value) in own.into_iter().flat_map(|runtime| &runtime.env) {
        launch.env.push((key.clone(), ctx.expand(value)?));
    }
    Ok(launch)
}

/// What a runtime told about itself in its last session on this machine.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Probe {
    pub protocol: Option<u16>,
    pub version: Option<String>,
    /// Id and name.
    pub models: Vec<(String, String)>,
    /// The thinking levels: id and name.
    pub efforts: Vec<(String, String)>,
    /// The model of a new session before one was asked for.
    pub model: Option<String>,
    /// The thinking level of the last new session.
    pub effort: Option<String>,
}

/// The probes of this machine, by runtime id.
pub fn probes(ctx: &Ctx) -> BTreeMap<String, Probe> {
    read_state(&ctx.home.path("runtimes.json"))
}

/// Keeps what a session of `id` told.
pub fn record(ctx: &Ctx, id: &str, probe: Probe) -> Result<()> {
    static WRITING: Mutex<()> = Mutex::new(());
    let _guard = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
    let mut all = probes(ctx);
    if all.get(id) == Some(&probe) {
        return Ok(());
    }
    all.insert(id.to_owned(), probe);
    write_state(&ctx.home.path("runtimes.json"), &all)
}

/// Every runtime with the machines that have it, for the app. `hosts` is the
/// fleet; the probes are this machine's.
pub fn views(ctx: &Ctx, hosts: &[HostView]) -> Vec<RuntimeView> {
    let settings = ctx.settings();
    let mut probes = probes(ctx);
    ids(&settings)
        .map(|id| {
            let probe = probes.remove(id).unwrap_or_default();
            RuntimeView {
                id: id.to_owned(),
                name: name(&settings, id),
                hosts: hosts
                    .iter()
                    .filter(|host| host.runtimes.iter().any(|runtime| runtime == id))
                    .map(|host| host.name.clone())
                    .collect(),
                protocol: probe.protocol,
                version: probe.version,
                models: probe.models,
                efforts: probe.efforts,
                model: probe.model,
                effort: probe.effort,
                custom: catalog::runtime(id).is_none(),
            }
        })
        .collect()
}

/// A JSON file of this machine only; empty when it is missing or damaged.
pub(crate) fn read_state<T: DeserializeOwned + Default>(path: &Path) -> T {
    let read = match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(io::Error::from),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return T::default(),
        Err(error) => Err(error),
    };
    read.unwrap_or_else(|error| {
        tracing::warn!("cannot read {}: {error}", path.display());
        T::default()
    })
}

/// Replaces the file whole, so a reader never sees half of it.
pub(crate) fn write_state<T: Serialize>(path: &Path, state: &T) -> Result<()> {
    let part = path.with_extension(format!("{}.part", std::process::id()));
    fs::write(&part, serde_json::to_vec_pretty(state)?)?;
    fs::rename(&part, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use niuma_core::{MemberSettings, RuntimeSettings};
    use serde_json::json;

    use super::*;

    fn task(runtime: Option<&str>, project: Option<&str>, member: &str) -> Task {
        serde_json::from_value(json!({
            "state": "inbox",
            "id": "T-0001",
            "title": "t",
            "member": member,
            "source": "owner",
            "runtime": runtime,
            "project": project,
            "created": "2026-12-30T00:00:00Z",
            "updated": "2026-12-30T00:00:00Z",
        }))
        .unwrap()
    }

    fn strings(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|&id| id.to_owned()).collect()
    }

    #[test]
    fn a_members_model_goes_to_its_first_runtime_only() {
        let mut settings = Settings {
            runtime_order: strings(&["claude", "codex"]),
            ..Settings::default()
        };
        settings.runtimes.insert(
            "codex".to_owned(),
            RuntimeSettings {
                model: Some("usual".to_owned()),
                ..RuntimeSettings::default()
            },
        );
        let member = |runtimes: &[&str]| MemberSettings {
            runtimes: strings(runtimes),
            model: Some("own".to_owned()),
            ..MemberSettings::default()
        };
        settings
            .members
            .insert("pinned".to_owned(), member(&["omp", "codex"]));
        settings.members.insert("follows".to_owned(), member(&[]));
        let installed = strings(&["omp", "claude", "codex"]);
        let model = |settings: &Settings, id: &str, runtime: &str| {
            choice_for(settings, &task(None, None, id), runtime, &installed).0
        };

        assert_eq!(model(&settings, "pinned", "omp").as_deref(), Some("own"));
        assert_eq!(
            model(&settings, "pinned", "codex").as_deref(),
            Some("usual")
        );
        assert_eq!(
            model(&settings, "follows", "claude").as_deref(),
            Some("own")
        );

        // A model picked for the task beats the member's.
        let mut picked = task(Some("codex"), None, "pinned");
        picked.meta.model_pin = Some("picked".to_owned());
        let asked = choice_for(&settings, &picked, "codex", &installed);
        assert_eq!(asked, (Some("picked".to_owned()), None));

        // With the first of the order turned off, the next one is the default.
        settings.runtimes.insert(
            "claude".to_owned(),
            RuntimeSettings {
                disabled: true,
                ..RuntimeSettings::default()
            },
        );
        assert_eq!(model(&settings, "follows", "codex").as_deref(), Some("own"));
    }

    #[test]
    fn pin_then_project_and_member_then_catalog() {
        let projects: Vec<Project> = serde_json::from_value(json!([{
            "slug": "web",
            "name": "Web",
            "runtimes": ["mine", "claude"],
            "created": "2026-12-30T00:00:00Z",
        }]))
        .unwrap();
        let mut settings = Settings {
            runtime_order: strings(&["omp", "codex"]),
            ..Settings::default()
        };
        settings.members.insert(
            "lead".to_owned(),
            MemberSettings {
                runtimes: strings(&["claude", "gemini", "codex"]),
                ..MemberSettings::default()
            },
        );
        settings.runtimes.insert(
            "codex".to_owned(),
            RuntimeSettings {
                disabled: true,
                ..RuntimeSettings::default()
            },
        );
        let order = |task: &Task| order_for(&settings, &projects, task);

        assert_eq!(order(&task(Some("kimi"), Some("web"), "lead")), ["kimi"]);
        assert!(order(&task(Some("codex"), None, "lead")).is_empty());
        assert_eq!(
            order(&task(None, Some("web"), "lead")),
            ["mine", "claude", "gemini"]
        );
        assert_eq!(order(&task(None, None, "reviewer")), ["omp"]);

        settings.runtime_order.clear();
        let all = order_for(&settings, &projects, &task(None, None, "reviewer"));
        let catalog: Vec<_> = RUNTIMES
            .iter()
            .map(|runtime| runtime.id)
            .filter(|id| *id != "codex")
            .collect();
        assert_eq!(all, catalog);
    }
}
