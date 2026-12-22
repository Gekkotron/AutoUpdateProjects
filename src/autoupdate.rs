//! Auto-update: which projects the service updates on its own, and when. The
//! global default lives in `settings.json`; a project may override it.

use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

use anyhow::Context;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use time::{Date, Duration, OffsetDateTime, Time, UtcOffset};

use crate::api::SELF_REPO;
use crate::jobs::JobRunner;
use crate::projects::ProjectStore;
use crate::upstream::{Upstream, UpstreamCache};

const FILE_NAME: &str = "settings.json";

/// A UTC time of day, as minutes since midnight. Written "HH:MM".
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct TimeOfDay(u16);

impl TimeOfDay {
    /// Accepts "H:MM" or "HH:MM" from 00:00 to 23:59.
    pub fn parse(text: &str) -> Option<Self> {
        let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
        let (h, m) = text.split_once(':')?;
        if !(1..=2).contains(&h.len()) || m.len() != 2 || !digits(h) || !digits(m) {
            return None;
        }
        let (h, m): (u16, u16) = (h.parse().ok()?, m.parse().ok()?);
        (h < 24 && m < 60).then_some(Self(h * 60 + m))
    }

    /// This time on the UTC day of `now`.
    fn on_day_of(self, now: OffsetDateTime) -> OffsetDateTime {
        now.to_offset(UtcOffset::UTC).replace_time(Time::MIDNIGHT)
            + Duration::minutes(self.0.into())
    }
}

impl fmt::Display for TimeOfDay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:02}:{:02}", self.0 / 60, self.0 % 60)
    }
}

impl Serialize for TimeOfDay {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for TimeOfDay {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text).ok_or_else(|| de::Error::custom("expected a time as HH:MM"))
    }
}

/// When a project is updated without being asked.
#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Debug, Default)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum AutoUpdate {
    #[default]
    Off,
    OnNewCommits,
    Daily {
        at: TimeOfDay,
    },
}

/// Service-wide settings, editable on the admin page.
#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Debug, Default)]
#[serde(default)]
pub struct Settings {
    /// Mode of every project that has no override.
    pub auto_update: AutoUpdate,
}

/// `settings.json` in the state directory.
pub struct SettingsStore {
    settings: RwLock<Settings>,
    file: PathBuf,
}

impl SettingsStore {
    /// A missing file means the defaults.
    pub fn open(state_dir: &Path) -> anyhow::Result<Self> {
        let file = state_dir.join(FILE_NAME);
        let settings = match fs::read_to_string(&file) {
            Ok(text) => serde_json::from_str(&text)
                .with_context(|| format!("invalid {}", file.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Settings::default(),
            Err(e) => return Err(e).with_context(|| format!("reading {}", file.display())),
        };
        Ok(Self {
            settings: RwLock::new(settings),
            file,
        })
    }

    pub fn get(&self) -> Settings {
        *self.settings.read().unwrap()
    }

    /// Saves (`settings.json.tmp` then rename) before changing what `get` returns.
    pub fn set_auto_update(&self, auto_update: AutoUpdate) -> Result<(), String> {
        let fail = |e: String| format!("could not save settings: {e}");
        let mut guard = self.settings.write().unwrap();
        let mut next = *guard;
        next.auto_update = auto_update;
        let json = serde_json::to_string_pretty(&next).map_err(|e| fail(e.to_string()))?;
        let tmp = self.file.with_extension("json.tmp");
        fs::write(&tmp, json).map_err(|e| fail(e.to_string()))?;
        fs::rename(&tmp, &self.file).map_err(|e| fail(e.to_string()))?;
        *guard = next;
        Ok(())
    }
}

/// What the service remembers about one project. Kept in RAM only, so a restart
/// forgets it: a daily slot missed or already passed is not caught up, and a
/// commit whose update failed may be tried once more.
#[derive(Default)]
pub struct ProjectMemory {
    /// False until the first evaluation since startup.
    seen: bool,
    /// Last upstream head an update was queued for.
    attempted: Option<String>,
    /// UTC day whose daily slot has been dealt with.
    daily_done: Option<Date>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Decision {
    Nothing,
    /// The daily slot needs a `git fetch` made after it.
    NeedFetch,
    Enqueue,
}

/// What to do now for a project whose effective mode is `mode`.
pub fn decide(
    mode: AutoUpdate,
    upstream: Option<&Upstream>,
    busy: bool,
    now: OffsetDateTime,
    mem: &mut ProjectMemory,
) -> Decision {
    let first = !mem.seen;
    mem.seen = true;
    match mode {
        AutoUpdate::Off => Decision::Nothing,
        AutoUpdate::OnNewCommits => enqueue_if_eligible(upstream, busy, mem),
        AutoUpdate::Daily { at } => {
            let slot = at.on_day_of(now);
            let today = slot.date();
            if now < slot {
                return Decision::Nothing;
            }
            if first {
                mem.daily_done = Some(today);
            }
            // A busy project is not fetched, so asking for a fetch now would
            // only make the refresher spin until its job ends.
            if mem.daily_done == Some(today) || busy {
                return Decision::Nothing;
            }
            let Some(u) = upstream else {
                return Decision::Nothing;
            };
            if u.fetched_at.is_some_and(|t| t >= slot) {
                mem.daily_done = Some(today);
                enqueue_if_eligible(upstream, busy, mem)
            } else if u.error.is_some() && u.checked_at >= slot {
                mem.daily_done = Some(today);
                Decision::Nothing
            } else {
                Decision::NeedFetch
            }
        }
    }
}

/// Only a clean fast-forward, and only once per upstream head.
fn enqueue_if_eligible(
    upstream: Option<&Upstream>,
    busy: bool,
    mem: &mut ProjectMemory,
) -> Decision {
    let Some(u) = upstream else {
        return Decision::Nothing;
    };
    let fast_forward = u.error.is_none() && u.behind > Some(0) && u.ahead == Some(0);
    if busy || !fast_forward || u.upstream_head.is_none() || mem.attempted == u.upstream_head {
        return Decision::Nothing;
    }
    mem.attempted.clone_from(&u.upstream_head);
    Decision::Enqueue
}

/// Queues the updates that are due, this service's own project last.
pub(crate) fn run_pass(
    store: &ProjectStore,
    runner: &JobRunner,
    cache: &UpstreamCache,
    settings: &SettingsStore,
    memory: &mut HashMap<String, ProjectMemory>,
) {
    let default = settings.get().auto_update;
    let mut projects = store.list();
    memory.retain(|name, _| projects.iter().any(|p| p.name == *name));
    // Stable sort: store order otherwise.
    projects.sort_by_key(|p| p.repo.eq_ignore_ascii_case(SELF_REPO));
    let mut need_fetch = false;
    for project in &projects {
        let upstream = cache.get(&project.name);
        // A job that ended after the last check makes that check out of date.
        let outdated = upstream.as_ref().is_some_and(|u| {
            runner
                .last_for(&project.name)
                .and_then(|j| j.finished_at)
                .is_some_and(|t| t > u.checked_at)
        });
        // Updating this service restarts it, so it also waits for the projects
        // still to be fetched: they would be queued behind it.
        let held = need_fetch && project.repo.eq_ignore_ascii_case(SELF_REPO);
        let busy = outdated || held || runner.is_busy(&project.name);
        let decision = decide(
            project.auto_update.unwrap_or(default),
            upstream.as_ref(),
            busy,
            OffsetDateTime::now_utc(),
            memory.entry(project.name.clone()).or_default(),
        );
        match decision {
            Decision::Nothing => {}
            Decision::NeedFetch => need_fetch = true,
            Decision::Enqueue => match runner.enqueue(&project.name) {
                Ok(_) => tracing::info!("auto-update: queued {}", project.name),
                Err(e) => tracing::warn!("auto-update: cannot queue {}: {e}", project.name),
            },
        }
    }
    if need_fetch {
        cache.request_refresh();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    fn tod(s: &str) -> TimeOfDay {
        TimeOfDay::parse(s).unwrap()
    }

    fn daily() -> AutoUpdate {
        AutoUpdate::Daily { at: tod("04:00") }
    }

    /// Behind by two commits, fetched at `fetched`.
    fn behind(head: &str, fetched: OffsetDateTime) -> Upstream {
        Upstream {
            behind: Some(2),
            ahead: Some(0),
            upstream_head: Some(head.into()),
            error: None,
            checked_at: fetched,
            fetched_at: Some(fetched),
        }
    }

    const NOW: OffsetDateTime = datetime!(2026-03-10 12:00 UTC);

    fn on_commits(u: &Upstream, busy: bool, mem: &mut ProjectMemory) -> Decision {
        decide(AutoUpdate::OnNewCommits, Some(u), busy, NOW, mem)
    }

    #[test]
    fn time_of_day_parses_and_prints() {
        for (text, printed) in [("0:00", "00:00"), ("4:05", "04:05"), ("23:59", "23:59")] {
            assert_eq!(tod(text).to_string(), printed);
        }
        for bad in [
            "", "4", "24:00", "12:60", "12:5", "123:00", "+1:00", "ab:cd", "04:00:00", " 4:00",
        ] {
            assert_eq!(TimeOfDay::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn modes_serialize_with_a_tag() {
        for (mode, json) in [
            (AutoUpdate::Off, r#"{"mode":"off"}"#),
            (AutoUpdate::OnNewCommits, r#"{"mode":"on_new_commits"}"#),
            (daily(), r#"{"mode":"daily","at":"04:00"}"#),
        ] {
            assert_eq!(serde_json::to_string(&mode).unwrap(), json);
            assert_eq!(serde_json::from_str::<AutoUpdate>(json).unwrap(), mode);
        }
        assert!(serde_json::from_str::<AutoUpdate>(r#"{"mode":"daily","at":"25:00"}"#).is_err());
    }

    #[test]
    fn off_never_enqueues() {
        let mut mem = ProjectMemory::default();
        let u = behind("a", NOW);
        let d = decide(AutoUpdate::Off, Some(&u), false, NOW, &mut mem);
        assert_eq!(d, Decision::Nothing);
    }

    #[test]
    fn only_clean_fast_forwards_are_eligible() {
        let ok = behind("a", NOW);
        let variants = [
            Upstream {
                behind: Some(0),
                ..ok.clone()
            },
            Upstream {
                ahead: Some(1),
                ..ok.clone()
            },
            Upstream {
                behind: Some(0),
                ahead: Some(1),
                ..ok.clone()
            },
            Upstream {
                error: Some("fetch failed".into()),
                ..ok.clone()
            },
        ];
        for u in variants {
            let d = on_commits(&u, false, &mut ProjectMemory::default());
            assert_eq!(d, Decision::Nothing, "{u:?}");
        }
        let mut mem = ProjectMemory::default();
        assert_eq!(on_commits(&ok, true, &mut mem), Decision::Nothing);
        let d = decide(AutoUpdate::OnNewCommits, None, false, NOW, &mut mem);
        assert_eq!(d, Decision::Nothing);
        // Being busy did not use up the head.
        assert_eq!(on_commits(&ok, false, &mut mem), Decision::Enqueue);
    }

    #[test]
    fn a_head_is_tried_once() {
        let mut mem = ProjectMemory::default();
        let a = behind("a", NOW);
        assert_eq!(on_commits(&a, false, &mut mem), Decision::Enqueue);
        assert_eq!(on_commits(&a, false, &mut mem), Decision::Nothing);
        let b = behind("b", NOW);
        assert_eq!(on_commits(&b, false, &mut mem), Decision::Enqueue);
    }

    #[test]
    fn daily_waits_for_the_slot_and_a_fresh_fetch() {
        let mut mem = ProjectMemory::default();
        let stale = behind("a", datetime!(2026-03-10 03:50 UTC));
        let at =
            |now, u: &Upstream, mem: &mut ProjectMemory| decide(daily(), Some(u), false, now, mem);

        let before = datetime!(2026-03-10 03:59 UTC);
        assert_eq!(at(before, &stale, &mut mem), Decision::Nothing);
        let after = datetime!(2026-03-10 04:00 UTC);
        assert_eq!(at(after, &stale, &mut mem), Decision::NeedFetch);
        let fresh = behind("a", after);
        assert_eq!(at(after, &fresh, &mut mem), Decision::Enqueue);
        // Later commits wait for the next slot.
        let newer = behind("b", NOW);
        assert_eq!(at(NOW, &newer, &mut mem), Decision::Nothing);

        let next = datetime!(2026-03-11 04:01 UTC);
        assert_eq!(at(next, &newer, &mut mem), Decision::NeedFetch);
        let newer = behind("b", next);
        assert_eq!(at(next, &newer, &mut mem), Decision::Enqueue);
    }

    #[test]
    fn daily_day_without_commits_is_done() {
        let mut mem = ProjectMemory::default();
        let before = datetime!(2026-03-10 03:00 UTC);
        decide(daily(), None, false, before, &mut mem);
        let current = Upstream {
            behind: Some(0),
            ..behind("a", NOW)
        };
        let d = decide(daily(), Some(&current), false, NOW, &mut mem);
        assert_eq!(d, Decision::Nothing);
        let d = decide(daily(), Some(&behind("b", NOW)), false, NOW, &mut mem);
        assert_eq!(d, Decision::Nothing);
    }

    #[test]
    fn daily_skips_the_day_when_the_check_fails_after_the_slot() {
        let mut mem = ProjectMemory::default();
        let before = datetime!(2026-03-10 03:00 UTC);
        decide(daily(), None, false, before, &mut mem);
        let failed = Upstream {
            error: Some("fetch failed".into()),
            checked_at: NOW,
            ..behind("a", before)
        };
        let d = decide(daily(), Some(&failed), false, NOW, &mut mem);
        assert_eq!(d, Decision::Nothing);
        let d = decide(daily(), Some(&behind("a", NOW)), false, NOW, &mut mem);
        assert_eq!(d, Decision::Nothing);
    }

    #[test]
    fn daily_busy_project_is_evaluated_once_free() {
        let mut mem = ProjectMemory::default();
        let before = datetime!(2026-03-10 03:00 UTC);
        decide(daily(), None, false, before, &mut mem);
        let stale = behind("a", before);
        let d = decide(daily(), Some(&stale), true, NOW, &mut mem);
        assert_eq!(d, Decision::Nothing);
        let d = decide(daily(), Some(&stale), false, NOW, &mut mem);
        assert_eq!(d, Decision::NeedFetch);
    }

    #[test]
    fn daily_slot_passed_at_startup_is_done() {
        let mut mem = ProjectMemory::default();
        let u = behind("a", NOW);
        let d = decide(daily(), Some(&u), false, NOW, &mut mem);
        assert_eq!(d, Decision::Nothing);
        let d = decide(daily(), Some(&u), false, NOW, &mut mem);
        assert_eq!(d, Decision::Nothing);
        let next = datetime!(2026-03-11 04:00 UTC);
        let d = decide(daily(), Some(&behind("a", next)), false, next, &mut mem);
        assert_eq!(d, Decision::Enqueue);
    }

    #[test]
    fn settings_default_then_round_trip() {
        let tmp = tempfile::tempdir().unwrap();
        let store = SettingsStore::open(tmp.path()).unwrap();
        assert_eq!(store.get(), Settings::default());
        store.set_auto_update(daily()).unwrap();
        let again = SettingsStore::open(tmp.path()).unwrap();
        assert_eq!(again.get().auto_update, daily());
    }

    #[test]
    fn empty_settings_use_defaults_and_invalid_ones_fail() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join(FILE_NAME);
        fs::write(&file, "{}").unwrap();
        let store = SettingsStore::open(tmp.path()).unwrap();
        assert_eq!(store.get(), Settings::default());
        fs::write(&file, "{ not json").unwrap();
        let err = SettingsStore::open(tmp.path()).err().unwrap();
        assert!(format!("{err:#}").contains(FILE_NAME));
    }
}
