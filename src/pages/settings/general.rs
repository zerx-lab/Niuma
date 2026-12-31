//! Who the owner is, how much the team decides, how long and how many runs
//! go, what talks and answers, idle work and the machines' limits.

use std::{cell::RefCell, rc::Rc};

use brayer::{
    kit::{ComboHandle, SwitchHandle},
    ui::{Document, EventKind, NodeId, Tag},
};
use jiff::tz::TimeZone;
use niuma_core::{
    Autonomy, IdleMode, Language, ModelChoice, ResourceSettings, RunSettings, Settings, Status,
};

use super::{
    Latest,
    form::{self, Checks, Dropdown, Form, Label, Radios},
    version::Version,
};
use crate::{
    pages::{Ctx, View},
    shell::Link,
    state::Changes,
    text,
    ui::text_element,
};

const LEVELS: [Autonomy; 3] = [
    Autonomy::Onboarding,
    Autonomy::Assisted,
    Autonomy::Autonomous,
];

pub(super) const fn autonomy_id(level: Autonomy) -> &'static str {
    match level {
        Autonomy::Onboarding => "onboarding",
        Autonomy::Assisted => "assisted",
        Autonomy::Autonomous => "autonomous",
    }
}

pub(super) fn autonomy_of(id: &str) -> Option<Autonomy> {
    LEVELS.into_iter().find(|&level| autonomy_id(level) == id)
}

/// The models `runtime` offered, or those of every runtime.
pub(super) fn models(status: &Status, runtime: Option<&str>) -> Vec<String> {
    let mut models: Vec<String> = status
        .runtimes
        .iter()
        .filter(|held| runtime.is_none_or(|id| held.id == id))
        .flat_map(|held| held.models.iter().map(|(id, _)| id.clone()))
        .collect();
    models.sort_unstable();
    models.dedup();
    models
}

/// The installed runtimes, `(id, name)`, after the choice of none.
pub(super) fn runtime_options(status: &Status, none: &str) -> Vec<(String, String)> {
    std::iter::once((String::new(), none.to_owned()))
        .chain(crate::agent::offered(&status.runtimes, &[]))
        .collect()
}

/// A trimmed text, or none when empty.
pub(super) fn filled(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

fn count(
    fields: &mut Form<Settings>,
    doc: &mut Document,
    card: NodeId,
    label: Label,
    least: u32,
    get: fn(&RunSettings) -> u32,
    set: fn(&mut RunSettings, u32),
) {
    fields.text(
        doc,
        card,
        label,
        "",
        move |s| get(&s.runs).to_string(),
        move |s, value| {
            set(&mut s.runs, form::whole(value, least)?);
            Ok(())
        },
    );
}

fn amount(
    fields: &mut Form<Settings>,
    doc: &mut Document,
    card: NodeId,
    label: Label,
    most: f64,
    get: fn(&ResourceSettings) -> f64,
    set: fn(&mut ResourceSettings, f64),
) {
    fields.text(
        doc,
        card,
        label,
        "",
        move |s| get(&s.resources).to_string(),
        move |s, value| {
            let number = form::whole(value, 0.0_f64)?;
            if !number.is_finite() || number > most {
                return Err(text::at_most(most));
            }
            set(&mut s.resources, number);
            Ok(())
        },
    );
}

/// The dropdown and field of one [`ModelChoice`].
fn model_choice(
    fields: &mut Form<Settings>,
    doc: &mut Document,
    card: NodeId,
    (id, label): (&str, &str),
    get: fn(&Settings) -> &ModelChoice,
    set: fn(&mut Settings) -> &mut ModelChoice,
) -> (Dropdown, ComboHandle) {
    let runtime = fields.select(
        doc,
        card,
        (&format!("{id}-runtime"), label, ""),
        move |s| get(s).runtime.clone().unwrap_or_default(),
        move |s, value| {
            let (choice, runtime) = (set(s), filled(value));
            // A thinking level belongs to its runtime.
            if choice.runtime != runtime {
                choice.effort = None;
            }
            choice.runtime = runtime;
            Ok(())
        },
    );
    let model = fields.combo(
        doc,
        card,
        (&format!("{id}-model"), text::MODEL.get(), ""),
        text::MODEL_DEFAULT.get(),
        move |s| get(s).model.clone().unwrap_or_default(),
        move |s, value| {
            set(s).model = filled(value);
            Ok(())
        },
    );
    (runtime, model)
}

pub struct General {
    latest: Latest,
    form: Rc<RefCell<Form<Settings>>>,
    choices: [(Dropdown, ComboHandle); 2],
    /// The models last suggested for each choice.
    suggested: [Vec<String>; 2],
    judge: SwitchHandle,
    idle: SwitchHandle,
    projects: Checks,
    version: Version,
}

impl General {
    pub fn mount(doc: &mut Document, parent: NodeId, link: &Link, latest: Latest) -> Self {
        let mut fields = Form::<Settings>::default();

        let you = form::group(doc, parent, text::GENERAL_YOU.get(), "");
        fields.text(
            doc,
            you,
            (
                "owner-name",
                text::OWNER_NAME.get(),
                text::OWNER_NAME_HINT.get(),
            ),
            "",
            |s| s.owner.name.clone(),
            |s, value| {
                value.trim().clone_into(&mut s.owner.name);
                Ok(())
            },
        );
        fields.text(
            doc,
            you,
            (
                "owner-github",
                text::OWNER_GITHUB.get(),
                text::OWNER_GITHUB_HINT.get(),
            ),
            "",
            |s| s.owner.github.clone(),
            |s, value| {
                let login = value.trim().trim_start_matches('@');
                if !login.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
                    return Err(text::GITHUB_INVALID.get().to_owned());
                }
                login.clone_into(&mut s.owner.github);
                Ok(())
            },
        );
        fields.segmented(
            doc,
            you,
            (
                "owner-language",
                text::LANGUAGE.get(),
                text::LANGUAGE_HINT.get(),
            ),
            &[
                ("zh", text::LANGUAGE_ZH.get()),
                ("en", text::LANGUAGE_EN.get()),
            ],
            |s| {
                match s.owner.language {
                    Language::Zh => "zh",
                    Language::En => "en",
                }
                .to_owned()
            },
            |s, value| {
                s.owner.language = if value == "en" {
                    Language::En
                } else {
                    Language::Zh
                };
                Ok(())
            },
        );
        fields.text(
            doc,
            you,
            (
                "owner-timezone",
                text::TIMEZONE.get(),
                text::TIMEZONE_HINT.get(),
            ),
            "Asia/Shanghai",
            |s| s.owner.timezone.clone(),
            |s, value| {
                let name = value.trim();
                TimeZone::get(name).map_err(|_| text::unknown_timezone(name))?;
                name.clone_into(&mut s.owner.timezone);
                Ok(())
            },
        );

        let autonomy = form::group(doc, parent, text::AUTONOMY.get(), text::AUTONOMY_HINT.get());
        fields.custom(
            doc,
            autonomy,
            ("autonomy", "", ""),
            |doc, slot| {
                let ids = LEVELS.map(autonomy_id);
                Radios::new(
                    doc,
                    slot,
                    "autonomy",
                    "frm-cards",
                    &ids,
                    |doc, button, at| {
                        let (name, about) = text::LEVELS[at];
                        text_element(doc, button, Tag::Span, "frm-card-name", name.get());
                        text_element(doc, button, Tag::Span, "frm-card-about", about.get());
                    },
                )
            },
            |s| autonomy_id(s.autonomy).to_owned(),
            |s, value| {
                s.autonomy = autonomy_of(value).ok_or_else(|| text::PICK_ONE.get().to_owned())?;
                Ok(())
            },
        );

        let limits = form::group(doc, parent, text::LIMITS.get(), text::LIMITS_HINT.get());
        fields.text(
            doc,
            limits,
            (
                "owner-parallel",
                text::OWNER_PARALLEL.get(),
                text::OWNER_PARALLEL_HINT.get(),
            ),
            text::AUTO.get(),
            |s| form::number_text(s.resources.owner_parallel),
            |s, value| {
                s.resources.owner_parallel = form::optional_whole(value, 0)?;
                Ok(())
            },
        );
        count(
            &mut fields,
            doc,
            limits,
            ("run-timeout", text::RUN_TIMEOUT.get(), ""),
            1,
            |r| r.timeout_minutes,
            |r, n| r.timeout_minutes = n,
        );
        count(
            &mut fields,
            doc,
            limits,
            (
                "run-checkpoint",
                text::RUN_CHECKPOINT.get(),
                text::RUN_CHECKPOINT_HINT.get(),
            ),
            0,
            |r| r.checkpoint_minutes,
            |r, n| r.checkpoint_minutes = n,
        );
        count(
            &mut fields,
            doc,
            limits,
            ("run-stall", text::RUN_STALL.get(), ""),
            1,
            |r| r.stall_minutes,
            |r, n| r.stall_minutes = n,
        );
        count(
            &mut fields,
            doc,
            limits,
            ("run-attempts", text::RUN_ATTEMPTS.get(), ""),
            1,
            |r| r.max_attempts,
            |r, n| r.max_attempts = n,
        );
        count(
            &mut fields,
            doc,
            limits,
            (
                "run-followups",
                text::RUN_FOLLOWUPS.get(),
                text::RUN_FOLLOWUPS_HINT.get(),
            ),
            0,
            |r| r.max_followup_depth,
            |r, n| r.max_followup_depth = n,
        );
        count(
            &mut fields,
            doc,
            limits,
            (
                "run-reminders",
                text::RUN_REMINDERS.get(),
                text::RUN_REMINDERS_HINT.get(),
            ),
            0,
            |r| r.reminders,
            |r, n| r.reminders = n,
        );

        let models = form::group(doc, parent, text::MODELS.get(), text::MODELS_HINT.get());
        let brain = model_choice(
            &mut fields,
            doc,
            models,
            ("brain", text::BRAIN_RUNTIME.get()),
            |s| &s.brain,
            |s| &mut s.brain,
        );
        let judge_switch = {
            let (latest, link) = (latest.clone(), link.clone());
            form::switch(
                doc,
                models,
                "judge-enabled",
                text::JUDGE.get(),
                text::JUDGE_HINT.get(),
                move |doc, on| latest.save(doc, &link, |s| s.judge.enabled = on),
            )
        };
        let judge = model_choice(
            &mut fields,
            doc,
            models,
            ("judge", text::JUDGE_RUNTIME.get()),
            |s| &s.judge.model,
            |s| &mut s.judge.model,
        );

        let idle_card = form::group(doc, parent, text::IDLE.get(), text::IDLE_HINT.get());
        let idle = {
            let (latest, link) = (latest.clone(), link.clone());
            form::switch(
                doc,
                idle_card,
                "idle-enabled",
                text::IDLE_ENABLED.get(),
                "",
                move |doc, on| {
                    latest.save(doc, &link, |s| {
                        s.idle.mode = if on { IdleMode::Menu } else { IdleMode::Off };
                    });
                },
            )
        };
        fields.segmented(
            doc,
            idle_card,
            (
                "idle-mode",
                text::IDLE_MODE.get(),
                text::IDLE_MODE_HINT.get(),
            ),
            &[
                ("menu", text::IDLE_MENU.get()),
                ("explore", text::IDLE_EXPLORE.get()),
            ],
            |s| {
                if s.idle.mode == IdleMode::Explore {
                    "explore"
                } else {
                    "menu"
                }
                .to_owned()
            },
            |s, value| {
                // Off stays off: only the switch turns idle work on.
                if s.idle.mode != IdleMode::Off {
                    s.idle.mode = if value == "explore" {
                        IdleMode::Explore
                    } else {
                        IdleMode::Menu
                    };
                }
                Ok(())
            },
        );
        fields.text(
            doc,
            idle_card,
            ("idle-after", text::IDLE_AFTER.get(), ""),
            "",
            |s| s.idle.after_minutes.to_string(),
            |s, value| {
                s.idle.after_minutes = form::whole(value, 1)?;
                Ok(())
            },
        );
        fields.text(
            doc,
            idle_card,
            ("idle-cooldown", text::IDLE_COOLDOWN.get(), ""),
            "",
            |s| s.idle.cooldown_minutes.to_string(),
            |s, value| {
                s.idle.cooldown_minutes = form::whole(value, 1)?;
                Ok(())
            },
        );
        let projects = fields.custom(
            doc,
            idle_card,
            (
                "idle-projects",
                text::IDLE_PROJECTS.get(),
                text::IDLE_PROJECTS_HINT.get(),
            ),
            |doc, slot| Checks::new(doc, slot, "idle-project", |_| {}),
            |s| form::join_lines(&s.idle.projects),
            |s, value| {
                s.idle.projects = form::lines(value);
                Ok(())
            },
        );

        let machines = form::group(
            doc,
            parent,
            text::RESOURCES.get(),
            text::RESOURCES_HINT.get(),
        );
        let disk = f64::MAX;
        amount(
            &mut fields,
            doc,
            machines,
            ("disk-min", text::DISK_MIN.get(), text::DISK_MIN_HINT.get()),
            disk,
            |r| r.disk_min_gb,
            |r, n| r.disk_min_gb = n,
        );
        amount(
            &mut fields,
            doc,
            machines,
            (
                "disk-hard",
                text::DISK_HARD.get(),
                text::DISK_HARD_HINT.get(),
            ),
            disk,
            |r| r.disk_hard_min_gb,
            |r, n| r.disk_hard_min_gb = n,
        );
        amount(
            &mut fields,
            doc,
            machines,
            ("mem-min", text::MEM_MIN.get(), ""),
            100.0,
            |r| r.mem_min_pct,
            |r, n| r.mem_min_pct = n,
        );
        amount(
            &mut fields,
            doc,
            machines,
            ("mem-low", text::MEM_LOW.get(), text::MEM_LOW_HINT.get()),
            100.0,
            |r| r.mem_low_pct,
            |r, n| r.mem_low_pct = n,
        );
        amount(
            &mut fields,
            doc,
            machines,
            ("mem-agent", text::MEM_PER_AGENT.get(), ""),
            disk,
            |r| r.mem_per_agent_gb,
            |r, n| r.mem_per_agent_gb = n,
        );
        amount(
            &mut fields,
            doc,
            machines,
            ("load-mid", text::LOAD_MID.get(), text::LOAD_HINT.get()),
            1.0,
            |r| r.load_mid,
            |r, n| r.load_mid = n,
        );
        amount(
            &mut fields,
            doc,
            machines,
            ("load-high", text::LOAD_HIGH.get(), ""),
            1.0,
            |r| r.load_high,
            |r, n| r.load_high = n,
        );
        amount(
            &mut fields,
            doc,
            machines,
            ("load-heavy", text::LOAD_HEAVY.get(), ""),
            1.0,
            |r| r.heavy_max_load,
            |r, n| r.heavy_max_load = n,
        );

        let save = fields.footer(doc, parent, "general-save", text::SAVE.get());
        let form = Rc::new(RefCell::new(fields));
        {
            let (latest, link, form) = (latest.clone(), link.clone(), Rc::clone(&form));
            doc.on(save, EventKind::Click, move |doc, _| {
                latest.submit(doc, &link, &form);
            });
        }
        let version = Version::mount(doc, parent, link);
        Self {
            version,
            latest,
            form,
            choices: [brain, judge],
            suggested: [Vec::new(), Vec::new()],
            judge: judge_switch,
            idle,
            projects,
        }
    }
}

impl View for General {
    fn update(&mut self, doc: &mut Document, ctx: &Ctx, changes: Changes) {
        if changes.any(Changes::PROJECTS) {
            let items = ctx
                .store
                .projects
                .iter()
                .filter(|p| !p.archived)
                .map(|p| (p.slug.clone(), p.name.clone()))
                .collect();
            self.projects.items(doc, items);
        }
        if changes.any(Changes::SETTINGS | Changes::RELEASE) {
            self.version.update(doc, ctx);
        }
        if !changes.any(Changes::SETTINGS | Changes::STATUS) {
            return;
        }
        let settings = self.latest.get().clone();
        if changes.any(Changes::SETTINGS) {
            self.judge.set_checked(doc, settings.judge.enabled);
            let idle = settings.idle.mode != IdleMode::Off;
            self.idle.set_checked(doc, idle);
            let mut form = self.form.borrow_mut();
            form.merge(doc, &settings);
            form.confirm_saved(doc);
            for id in ["idle-mode", "idle-after", "idle-cooldown", "idle-projects"] {
                if let Some(row) = form.row(id) {
                    form::show(doc, row.root, idle);
                }
            }
        }
        let status = &ctx.store.status;
        let options = runtime_options(status, text::RUNTIME_DEFAULT.get());
        for ((runtime, model), suggested) in self.choices.iter().zip(&mut self.suggested) {
            form::set_options(doc, *runtime, &options);
            let chosen = form::Control::value(runtime, doc);
            let list = models(status, filled(&chosen).as_deref());
            if *suggested != list {
                model.set_suggestions(doc, list.clone());
                *suggested = list;
            }
        }
    }
}
