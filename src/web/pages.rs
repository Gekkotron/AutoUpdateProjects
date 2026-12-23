//! HTML templates. Every dynamic value goes through maud's escaping.

use maud::{DOCTYPE, Markup, html};
use time::OffsetDateTime;
use time::macros::format_description;

use crate::api::ProjectView;
use crate::autoupdate::AutoUpdate;
use crate::jobs::{Job, JobState};

/// The logo: a mini PC's face with an update arrow circling its status lamp.
/// Shapes carry classes so the header and the favicon share one set of rules.
macro_rules! mark_shapes {
    () => {
        "<rect class=\"box\" x=\"1\" y=\"1\" width=\"30\" height=\"30\" rx=\"8\"/>\
<path class=\"arc\" d=\"M21.46 9.49A8.5 8.5 0 1 1 9.49 10.54\"/>\
<path class=\"tip\" d=\"M11.8 7.78 7.04 8.48 11.94 12.6Z\"/>\
<circle class=\"led\" cx=\"16\" cy=\"16\" r=\"3\"/>"
    };
}

/// Fixed logo colours (it's a logo, not a status), with a lighter box in dark mode
/// so it doesn't sink into a dark header or tab strip.
macro_rules! mark_css {
    () => {
        ".mark .box{fill:#17202a}.mark .arc{fill:none;stroke:#f2f4f6;stroke-width:3;stroke-linecap:round}\
.mark .tip{fill:#f2f4f6}.mark .led{fill:#4cc98a}\
@media (prefers-color-scheme:dark){.mark .box{fill:#2b353f}}"
    };
}

/// Served at `/favicon.svg`; the root carries the `mark` class its own rules select on.
pub const FAVICON: &str = concat!(
    "<svg xmlns=\"http://www.w3.org/2000/svg\" class=\"mark\" viewBox=\"0 0 32 32\"><style>",
    mark_css!(),
    "</style>",
    mark_shapes!(),
    "</svg>"
);

const MARK: &str = concat!(
    "<svg class=\"mark\" viewBox=\"0 0 32 32\" aria-hidden=\"true\">",
    mark_shapes!(),
    "</svg>"
);

/// System fonts only: the CSP blocks web fonts and any image not served by this
/// service, so the logo is inline SVG and every other mark (lamps, row edges) is CSS.
const STYLE: &str = concat!(
    mark_css!(),
    "\
:root{color-scheme:light dark;--paper:#f2f4f6;--surface:#fff;--ink:#17202a;--muted:#5d6874;--rule:#dce1e6;\
--amber:#9a5800;--amber-bg:#fff0d4;--green:#1d7444;--green-bg:#e2f2e8;--red:#b42318;--red-bg:#fdeceb;\
--blue:#2353c0;--blue-bg:#e5edfc;--term:#0f1a24;--term-ink:#d3dce5;\
--mono:ui-monospace,SFMono-Regular,Menlo,Consolas,monospace}\
@media (prefers-color-scheme:dark){:root{--paper:#11161c;--surface:#192028;--ink:#e4e9ee;--muted:#98a3ae;--rule:#2b353f;\
--amber:#f2b552;--amber-bg:#382810;--green:#62cf92;--green-bg:#122d1e;--red:#ff8b80;--red-bg:#3a1714;\
--blue:#91b3ff;--blue-bg:#172548;--term:#0b1117}}\
*{box-sizing:border-box}\
body{margin:0;background:var(--paper);color:var(--ink);font:15px/1.5 system-ui,-apple-system,'Segoe UI',Roboto,sans-serif;\
font-variant-numeric:tabular-nums;-webkit-font-smoothing:antialiased}\
a{color:inherit;text-decoration-color:var(--rule);text-underline-offset:.2em}a:hover{text-decoration-color:currentColor}\
:focus-visible{outline:2px solid var(--blue);outline-offset:2px;border-radius:4px}\
.bar{background:var(--surface);border-bottom:1px solid var(--rule)}\
.wrap{max-width:72rem;margin:0 auto;padding:0 1.25rem}\
.bar .wrap{display:flex;flex-wrap:wrap;align-items:center;gap:.5rem 1.25rem;padding-top:.85rem;padding-bottom:.85rem}\
.brand{font-weight:700;letter-spacing:-.01em;text-decoration:none;margin-right:auto;display:flex;align-items:center;gap:.55rem}\
.mark{width:1.6rem;height:1.6rem;flex:none}\
.bar nav{display:flex;align-items:center;gap:1.1rem;font-size:.9rem}.bar nav a{text-decoration:none;color:var(--muted)}\
.bar nav a:hover{color:var(--ink)}\
main.wrap{padding-top:2rem;padding-bottom:3rem}\
h1{font-size:1.65rem;line-height:1.2;font-weight:700;letter-spacing:-.02em;margin:0 0 1.25rem}\
h2{font-size:1.05rem;margin:2.25rem 0 .75rem}\
p{margin:.5rem 0}.muted{color:var(--muted)}.mono{font-family:var(--mono);font-size:.85em}\
form.inline{display:inline}\
button{font:inherit;font-size:.875rem;font-weight:560;line-height:1.2;padding:.45rem .85rem;border-radius:7px;\
border:1px solid var(--rule);background:var(--surface);color:var(--ink);cursor:pointer}\
button:hover{border-color:var(--muted)}\
button.primary{background:var(--ink);border-color:var(--ink);color:var(--surface)}button.primary:hover{opacity:.86}\
button.danger{color:var(--red)}button.danger:hover{border-color:var(--red);background:var(--red-bg)}\
button.link{border:0;background:none;padding:0;color:var(--muted);font-weight:400;font-size:inherit}button.link:hover{color:var(--ink)}\
.toolbar{display:flex;flex-wrap:wrap;align-items:center;gap:.6rem;margin:0 0 1rem}.toolbar .summary{margin-right:auto}\
.summary strong{color:var(--amber)}\
.card{background:var(--surface);border:1px solid var(--rule);border-radius:10px}\
.card.table{overflow-x:auto}\
table{border-collapse:collapse;width:100%}\
th{font-size:.8rem;font-weight:600;color:var(--muted);text-align:left;padding:.65rem 1rem;border-bottom:1px solid var(--rule)}\
td{padding:.85rem 1rem;border-top:1px solid var(--rule);vertical-align:top}tbody tr:first-child td{border-top:0}\
tr.s-behind{--lamp:var(--amber)}tr.s-ok{--lamp:var(--green)}tr.s-unknown{--lamp:var(--rule)}tr.s-local{--lamp:var(--blue)}tr.s-bad{--lamp:var(--red)}\
td.project{box-shadow:inset 3px 0 0 var(--lamp,transparent)}\
.name{font-weight:650}.sub{font-size:.85rem;color:var(--muted)}.sub a{color:var(--muted)}\
.badge{display:inline-flex;align-items:center;gap:.4rem;padding:.15rem .55rem;border-radius:999px;font-size:.8rem;\
font-weight:560;white-space:nowrap;text-decoration:none}\
.badge::before{content:'';width:.42rem;height:.42rem;border-radius:50%;background:currentColor}\
.warn{background:var(--amber-bg);color:var(--amber)}.ok{background:var(--green-bg);color:var(--green)}\
.bad{background:var(--red-bg);color:var(--red)}.run,.local{background:var(--blue-bg);color:var(--blue)}\
.idle{color:var(--muted);border:1px solid var(--rule)}\
a.badge:hover{filter:brightness(.95)}\
.run::before{animation:blink 1.2s ease-in-out infinite}@keyframes blink{50%{opacity:.25}}\
@media (prefers-reduced-motion:reduce){.run::before{animation:none}}\
.when{display:block;margin-top:.3rem;font-size:.8rem;color:var(--muted)}.when a{color:inherit}\
.actions{display:flex;flex-wrap:wrap;align-items:center;justify-content:flex-end;gap:.4rem .85rem}\
.actions>a{font-size:.875rem;color:var(--muted)}.actions>a:hover{color:var(--ink)}\
.empty{padding:2.5rem 1.5rem;text-align:center}\
@media (max-width:760px){thead{display:none}table,tbody,tr,td{display:block}\
tr{border-top:1px solid var(--rule);box-shadow:inset 3px 0 0 var(--lamp,transparent)}tbody tr:first-child{border-top:0}\
td{border:0;padding:.3rem 1rem}td:first-child{padding-top:.9rem}td:last-child{padding-bottom:.9rem}\
td.project{box-shadow:none}.actions{justify-content:flex-start;padding-top:.3rem}}\
.form{max-width:36rem;padding:1.5rem}\
label{display:block;font-size:.875rem;font-weight:600;margin:1.1rem 0 .35rem}label:first-child{margin-top:0}\
label .opt{font-weight:400;color:var(--muted)}\
input[type=text],input[type=password],input[type=time],select,textarea{width:100%;font:inherit;color:inherit;background:var(--paper);\
border:1px solid var(--rule);border-radius:7px;padding:.5rem .65rem}\
textarea{font-family:var(--mono);font-size:.85rem}\
input:focus-visible,select:focus-visible,textarea:focus-visible{outline:2px solid var(--blue);outline-offset:0;border-color:transparent}\
.hint{font-size:.85rem;color:var(--muted);margin-top:1.25rem}.form-actions{margin-top:1.5rem}\
.err{background:var(--red-bg);color:var(--red);border-radius:7px;padding:.6rem .85rem;font-weight:560}\
.err a{color:inherit}.form-err{max-width:36rem}\
.login{max-width:24rem}\
.settings{margin-top:2.25rem}.settings h2{margin-top:0}\
.meta{display:flex;flex-wrap:wrap;align-items:center;gap:.4rem 1rem;margin:0 0 1rem;font-size:.9rem}\
pre{background:var(--term);color:var(--term-ink);font-family:var(--mono);font-size:.82rem;line-height:1.6;\
padding:1rem 1.25rem;border-radius:10px;overflow:auto;white-space:pre-wrap;max-height:70vh;margin:0}\
.history{list-style:none;padding:0;margin:0;overflow:hidden;font-size:.9rem}\
.history li{display:grid;grid-template-columns:7rem 6.5rem 1fr;align-items:center;gap:.4rem .9rem;padding:.6rem 1rem;border-top:1px solid var(--rule)}\
.history li:first-child{border-top:0}.history .badge{justify-self:start}.history li.current{box-shadow:inset 3px 0 0 var(--ink)}\
footer.wrap{padding-bottom:2rem;font-size:.8rem;color:var(--muted)}"
);

/// Values shown in the add/edit form (also what the user last submitted).
#[derive(Default, Clone)]
pub struct FormValues {
    pub repo: String,
    pub folder: String,
    pub name: String,
    pub timeout_minutes: String,
    pub health_url: String,
    pub env: String,
    /// "default" (or empty), else a `mode_value`.
    pub auto_update: String,
    pub auto_update_at: String,
}

/// Value of a mode in the auto-update selects.
pub fn mode_value(mode: AutoUpdate) -> &'static str {
    match mode {
        AutoUpdate::Off => "off",
        AutoUpdate::OnNewCommits => "new_commits",
        AutoUpdate::Daily { .. } => "daily",
    }
}

fn mode_label(mode: AutoUpdate) -> String {
    match mode {
        AutoUpdate::Off => "Off".into(),
        AutoUpdate::OnNewCommits => "When new commits land".into(),
        AutoUpdate::Daily { at } => format!("Daily at {at} UTC"),
    }
}

/// The options shared by the global and per-project selects.
fn mode_options(selected: &str) -> Markup {
    html! {
        @for (value, label) in [
            ("off", "Off"),
            ("new_commits", "When new commits land"),
            ("daily", "Daily at the time below"),
        ] {
            option value=(value) selected[selected == value] { (label) }
        }
    }
}

/// The global default, below the project list.
fn settings_card(default: AutoUpdate) -> Markup {
    let at = match default {
        AutoUpdate::Daily { at } => at.to_string(),
        _ => "04:00".into(),
    };
    html! {
        form.card.form.settings method="post" action="/settings/auto-update" {
            h2 { "Auto-update" }
            p.muted { "Default for projects set to \"Use default\"." }
            label for="auto_update" { "Mode" }
            select id="auto_update" name="auto_update" { (mode_options(mode_value(default))) }
            label for="auto_update_at" { "Time (UTC)" }
            input type="time" id="auto_update_at" name="auto_update_at" value=(at);
            div.form-actions { button.primary { "Save" } }
        }
    }
}

pub fn state_label(s: JobState) -> &'static str {
    match s {
        JobState::Queued => "queued",
        JobState::Running => "running",
        JobState::Succeeded => "succeeded",
        JobState::Failed => "failed",
        JobState::TimedOut => "timed_out",
    }
}

/// Badge colour class for a job state.
fn state_tone(s: JobState) -> &'static str {
    match s {
        JobState::Queued | JobState::Running => "run",
        JobState::Succeeded => "ok",
        JobState::Failed | JobState::TimedOut => "bad",
    }
}

fn state_badge(s: JobState) -> Markup {
    html! { span class={"badge " (state_tone(s))} id="state" { (state_label(s)) } }
}

pub fn is_active(s: JobState) -> bool {
    matches!(s, JobState::Queued | JobState::Running)
}

/// `HH:MM UTC` for today, otherwise `YYYY-MM-DD HH:MM UTC`.
pub fn fmt_time(t: OffsetDateTime) -> String {
    let t = t.to_offset(time::UtcOffset::UTC);
    let fmt = if t.date() == OffsetDateTime::now_utc().date() {
        format_description!("[hour]:[minute]")
    } else {
        format_description!("[year]-[month]-[day] [hour]:[minute]")
    };
    format!("{} UTC", t.format(&fmt).unwrap_or_default())
}

fn short(s: &str) -> String {
    s.chars().take(7).collect()
}

fn job_time(j: &Job) -> OffsetDateTime {
    j.finished_at.or(j.started_at).unwrap_or(j.queued_at)
}

fn layout(title: &str, logged_in: bool, body: Markup) -> Markup {
    html! {
        (DOCTYPE)
        html lang="en" {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                title { (title) " - geekom-updater" }
                link rel="icon" type="image/svg+xml" href="/favicon.svg";
                style { (maud::PreEscaped(STYLE)) }
            }
            body {
                header.bar {
                    div.wrap {
                        a.brand href="/" { (maud::PreEscaped(MARK)) "geekom-updater" }
                        @if logged_in {
                            nav {
                                a href="/" { "Projects" }
                                a href="/projects/new" { "Add project" }
                                form.inline method="post" action="/logout" { button.link { "Log out" } }
                            }
                        }
                    }
                }
                main.wrap {
                    h1 { (title) }
                    (body)
                }
                // Logged-in pages only, so the login page doesn't tell the LAN the version.
                @if logged_in {
                    footer.wrap { "geekom-updater v" (env!("CARGO_PKG_VERSION")) }
                }
            }
        }
    }
}

pub fn disabled() -> Markup {
    layout(
        "Web login disabled",
        false,
        html! {
            p { "Set an admin password on the server to turn it on:" }
            pre { "geekom-updater set-password" }
        },
    )
}

pub fn login(error: Option<&str>) -> Markup {
    layout(
        "Log in",
        false,
        html! {
            div.login {
                @if let Some(e) = error { p.err { (e) } }
                form.card.form method="post" action="/login" {
                    label for="password" { "Admin password" }
                    input type="password" id="password" name="password" autofocus;
                    div.form-actions { button.primary { "Log in" } }
                }
            }
        },
    )
}

/// How a checkout compares with its upstream branch.
#[derive(Clone, Copy, PartialEq)]
enum Sync {
    Current,
    Behind(u32),
    /// Local commits that are not on GitHub, nothing to pull.
    Ahead(u32),
    /// `(behind, ahead)`: both, so a fast-forward update will fail.
    Diverged(u32, u32),
}

/// `None` until checked, or when the check failed.
fn sync(v: &ProjectView) -> Option<Sync> {
    let u = v.upstream.as_ref()?;
    Some(match (u.behind?, u.ahead.unwrap_or(0)) {
        (0, 0) => Sync::Current,
        (b, 0) => Sync::Behind(b),
        (0, a) => Sync::Ahead(a),
        (b, a) => Sync::Diverged(b, a),
    })
}

fn commits(n: u32) -> String {
    format!("{n} {}", if n == 1 { "commit" } else { "commits" })
}

/// Row class driving the coloured edge.
fn row_class(v: &ProjectView) -> &'static str {
    match sync(v) {
        Some(Sync::Current) => "s-ok",
        Some(Sync::Behind(_)) => "s-behind",
        Some(Sync::Ahead(_)) => "s-local",
        Some(Sync::Diverged(..)) => "s-bad",
        None => "s-unknown",
    }
}

/// "Status" cell: how the checkout compares with its upstream branch, and the
/// commit it is at.
fn status(v: &ProjectView) -> Markup {
    let Some(u) = &v.upstream else {
        return html! { span.badge.idle { "Checking\u{2026}" } };
    };
    let github = format!("https://github.com/{}", v.repo);
    let state = sync(v);
    html! {
        @match state {
            Some(Sync::Current) => span.badge.ok { "Up to date" },
            Some(Sync::Behind(n)) => {
                @let text = html! { "Update available \u{b7} " (commits(n)) };
                @if let (Some(head), Some(upstream_head)) = (&v.head, &u.upstream_head) {
                    a.badge.warn href={(github) "/compare/" (head) "..." (upstream_head)}
                        target="_blank" rel="noopener noreferrer" title="See the new commits on GitHub" { (text) }
                } @else { span.badge.warn { (text) } }
            }
            Some(Sync::Ahead(n)) => span.badge.local
                title="The checkout has commits that are not on GitHub. Updating won't change them." {
                    (commits(n)) " not on GitHub"
                },
            Some(Sync::Diverged(b, a)) => span.badge.bad
                title="The checkout has local commits and is missing commits from GitHub, so an update will likely fail." {
                    "Diverged \u{b7} " (b) " behind, " (a) " local"
                },
            None => span.badge.idle title=[u.error.as_deref()] { "Check failed" },
        }
        span.when {
            @if let Some(head) = &v.head {
                "At "
                // A checkout with local commits is at a commit GitHub doesn't have.
                @if matches!(state, Some(Sync::Ahead(_) | Sync::Diverged(..))) {
                    span.mono { (short(head)) }
                } @else {
                    a.mono href={(github) "/commit/" (head)} target="_blank" rel="noopener noreferrer"
                        title="This commit on GitHub" { (short(head)) }
                }
                ", checked "
            } @else { "Checked " }
            (fmt_time(u.checked_at))
        }
    }
}

/// The commits a job moved the checkout through, linked to GitHub when `repo`
/// is given.
fn update_range(j: &Job, repo: Option<&str>) -> Option<Markup> {
    let (Some(before), Some(after)) = (&j.head_before, &j.head_after) else {
        return None;
    };
    if before == after {
        return Some(html! { "No new commits" });
    }
    let text = html! { "From " span.mono { (short(before)) } " to " span.mono { (short(after)) } };
    Some(match repo {
        Some(r) => html! {
            a href={"https://github.com/" (r) "/compare/" (before) "..." (after)}
                target="_blank" rel="noopener noreferrer" title="See these commits on GitHub" { (text) }
        },
        None => text,
    })
}

pub fn list(views: &[ProjectView], default: AutoUpdate, error: Option<&str>) -> Markup {
    let behind = |v: &ProjectView| v.upstream.as_ref().and_then(|u| u.behind);
    let outdated = views.iter().filter(|v| behind(v) > Some(0)).count();
    let all_current = !views.is_empty() && views.iter().all(|v| sync(v) == Some(Sync::Current));
    layout(
        "Projects",
        true,
        html! {
            @if let Some(e) = error { p.err { (e) } }
            @if views.is_empty() {
                div.card.empty {
                    p { "No projects yet. Add one to keep it updated from GitHub." }
                    p { a href="/projects/new" { "Add a project" } }
                }
            } @else {
                div.toolbar {
                    p.summary {
                        @if outdated > 0 {
                            strong { (outdated) " of " (views.len()) " projects have updates" }
                        } @else if all_current {
                            span.muted { "All projects are up to date" }
                        }
                    }
                    form.inline method="post" action="/check-updates" { button { "Check now" } }
                    form.inline method="post" action="/update-all" onsubmit="return confirm('Run the update script of every project?')" {
                        button.primary { "Update all" }
                    }
                }
                div.card.table {
                    table {
                        thead { tr { th { "Project" } th { "Status" } th { "Last update" } th { span.muted { "Actions" } } } }
                        tbody {
                            @for v in views {
                                @let folder = std::path::Path::new(&v.dir).file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
                                tr class=(row_class(v)) {
                                    td.project {
                                        div.name { (v.name) }
                                        div.sub {
                                            a.mono href={"https://github.com/" (v.repo)} target="_blank" rel="noopener noreferrer" { (v.repo) }
                                            @if folder != v.name { " in " span.mono { (folder) "/" } }
                                        }
                                        @match v.auto_update {
                                            AutoUpdate::Off => {},
                                            AutoUpdate::OnNewCommits => div.sub.muted { "Auto-updates when new commits land" },
                                            AutoUpdate::Daily { at } => div.sub.muted { "Auto-updates daily at " (at) " UTC" },
                                        }
                                    }
                                    td { (status(v)) }
                                    td {
                                        @if let Some(j) = &v.last_job {
                                            a class={"badge " (state_tone(j.state))} href={"/projects/" (v.name) "/log?job=" (j.id)} { (state_label(j.state)) }
                                            span.when { (fmt_time(job_time(j))) }
                                            @if let Some(r) = update_range(j, Some(&v.repo)) { span.when { (r) } }
                                        } @else { span.muted { "Never" } }
                                    }
                                    td {
                                        div.actions {
                                            form.inline method="post" action={"/projects/" (v.name) "/update"} {
                                                @if matches!(sync(v), Some(Sync::Behind(_))) { button.primary { "Update" } } @else { button { "Update" } }
                                            }
                                            a href={"/projects/" (v.name) "/log"} { "Log" }
                                            a href={"/projects/" (v.name) "/edit"} { "Edit" }
                                            form.inline method="post" action={"/projects/" (v.name) "/remove"} onsubmit="return confirm('Remove this project?')" {
                                                button.danger { "Remove" }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            (settings_card(default))
        },
    )
}

pub struct FormPage<'a> {
    /// `None` for the new-project form, else the project being edited.
    pub editing: Option<&'a str>,
    pub values: &'a FormValues,
    /// Candidate folders with whether an update script was detected in each.
    pub folders: &'a [(String, bool)],
    /// Detected update script (edit form only).
    pub script: Option<String>,
    /// Global auto-update default, named in the "Use default" option.
    pub default_mode: AutoUpdate,
    pub error: Option<&'a str>,
}

pub fn form(p: &FormPage) -> Markup {
    let action = match p.editing {
        Some(n) => format!("/projects/{n}/edit"),
        None => "/projects".to_string(),
    };
    let v = p.values;
    let opt = html! { span.opt { " (optional)" } };
    layout(
        if p.editing.is_some() {
            "Edit project"
        } else {
            "Add project"
        },
        true,
        html! {
            @if let Some(e) = p.error { p.err.form-err { (e) } }
            form.card.form method="post" action=(action) {
                label for="repo" { "GitHub repository " span.opt { "(owner/name)" } }
                input type="text" id="repo" name="repo" value=(v.repo) placeholder="owner/name" spellcheck="false";
                label for="folder" { "Folder" }
                select id="folder" name="folder" {
                    @let known = p.folders.iter().any(|(f, _)| *f == v.folder);
                    @if !known && p.editing.is_some() && !v.folder.is_empty() {
                        option value=(v.folder) selected { (v.folder) " (missing)" }
                    } @else if !known {
                        option value="" disabled selected { "\u{2014} pick a folder \u{2014}" }
                    }
                    @for (f, has_script) in p.folders {
                        option value=(f) selected[*f == v.folder] {
                            (f) @if *has_script { " (update.sh)" } @else { " (no update script)" }
                        }
                    }
                }
                label for="name" { "Name" (opt) }
                input type="text" id="name" name="name" value=(v.name);
                label for="timeout_minutes" { "Timeout in minutes" (opt) }
                input type="text" id="timeout_minutes" name="timeout_minutes" value=(v.timeout_minutes) inputmode="numeric";
                label for="health_url" { "Health URL" (opt) }
                input type="text" id="health_url" name="health_url" value=(v.health_url) placeholder="http://localhost:8080/health" spellcheck="false";
                label for="env" { "Environment " span.opt { "(one KEY=value per line)" } }
                textarea id="env" name="env" rows="5" spellcheck="false" { (v.env) }
                label for="auto_update" { "Auto-update" }
                select id="auto_update" name="auto_update" {
                    option value="default" selected[matches!(v.auto_update.as_str(), "" | "default")] {
                        "Use default (" (mode_label(p.default_mode)) ")"
                    }
                    (mode_options(&v.auto_update))
                }
                label for="auto_update_at" { "Auto-update time" }
                input type="time" id="auto_update_at" name="auto_update_at" value=(v.auto_update_at);
                p.hint { "Used with Daily. UTC." }
                p.hint {
                    "Update script: "
                    @if p.editing.is_some() {
                        @if let Some(s) = &p.script { span.mono { "./" (s) } " \u{2714}" } @else { "none found" }
                    } @else { "detected after you pick a folder (checked on save)" }
                }
                div.form-actions { button.primary { "Save" } }
            }
        },
    )
}

pub fn log(project: &str, job: Option<&Job>, text: &str, history: &[Job]) -> Markup {
    layout(
        &format!("{project} log"),
        true,
        html! {
            @if let Some(j) = job {
                div.meta {
                    (state_badge(j.state))
                    span.muted { (fmt_time(job_time(j))) }
                    @if let Some(r) = update_range(j, None) { span.muted { (r) } }
                }
                @if let Some(e) = &j.error { p.err { (e) } }
                pre id="log" data-url={"/projects/" (project) "/log.txt?job=" (j.id)}
                    data-active=(is_active(j.state)) { (text) }
                @if is_active(j.state) {
                    script { (maud::PreEscaped(POLL_JS)) }
                }
            } @else {
                div.card.empty { p.muted { "This project hasn't been updated yet." } }
            }
            @if !history.is_empty() {
                h2 { "History" }
                ul.card.history {
                    @for h in history {
                        li.current[job.is_some_and(|j| j.id == h.id)] {
                            span class={"badge " (state_tone(h.state))} { (state_label(h.state)) }
                            a href={"/projects/" (project) "/log?job=" (h.id)} { (fmt_time(job_time(h))) }
                            span.mono.muted { (h.id) }
                        }
                    }
                }
            }
        },
    )
}

/// Polls the plain-text log while the job is queued/running. Only ever sets
/// `textContent`, so log output can never inject markup. A redirect (expired
/// session) or an error status stops polling with a message; network errors
/// back off up to 30 s; a finished job reloads the page so the error line and
/// commit heads appear.
const POLL_JS: &str = "(function(){var pre=document.getElementById('log'),st=document.getElementById('state'),d=2000;\
function msg(t,href){var p=document.createElement('p');p.className='err';if(href){var a=document.createElement('a');a.href=href;a.textContent=t;p.appendChild(a);}else{p.textContent=t;}pre.parentNode.insertBefore(p,pre);}\
function retry(){setTimeout(tick,d);d=Math.min(d*2,30000);}\
function tick(){fetch(pre.dataset.url).then(function(r){\
if(r.redirected){msg('Session expired - log in again','/login');return;}\
if(!r.ok){msg(r.status===404?'Job not found':'Could not load the log (HTTP '+r.status+')');return;}\
var s=r.headers.get('X-Job-State');\
return r.text().then(function(t){d=2000;pre.textContent=t;if(s){st.textContent=s;}\
if(s==='queued'||s==='running'){setTimeout(tick,d);}else if(s){location.reload();}});}).catch(retry);}\
setTimeout(tick,d);})();";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::upstream::Upstream;

    fn view(behind: u32, ahead: u32) -> ProjectView {
        ProjectView {
            name: "r".into(),
            repo: "o/r".into(),
            dir: "r".into(),
            script: None,
            head: Some("aaa".into()),
            last_job: None,
            upstream: Some(Upstream {
                behind: Some(behind),
                ahead: Some(ahead),
                upstream_head: Some("bbb".into()),
                error: None,
                checked_at: OffsetDateTime::now_utc(),
                fetched_at: None,
            }),
            auto_update: AutoUpdate::Off,
            auto_update_default: true,
        }
    }

    fn render(v: ProjectView) -> String {
        list(&[v], AutoUpdate::Off, None).into_string()
    }

    #[test]
    fn list_links_repo_and_labels_status() {
        let page = render(view(2, 0));
        assert!(page.contains(r#"href="https://github.com/o/r""#));
        assert!(page.contains("Update available \u{b7} 2 commits"));
        assert!(page.contains(r#"href="https://github.com/o/r/compare/aaa...bbb""#));
        assert!(page.contains("1 of 1 projects have updates"));

        let page = render(view(0, 0));
        assert!(page.contains("Up to date"));
        assert!(!page.contains("Update available"));
        assert!(page.contains(r#"href="https://github.com/o/r/commit/aaa""#));
        assert!(page.contains("All projects are up to date"));
    }

    #[test]
    fn local_commits_are_not_up_to_date() {
        let page = render(view(0, 1));
        assert!(page.contains("1 commit not on GitHub"), "{page}");
        assert!(!page.contains("Up to date") && !page.contains("All projects are up to date"));
        // GitHub doesn't have the local HEAD, so don't link to it.
        assert!(!page.contains("/commit/aaa"));

        let page = render(view(2, 1));
        assert!(page.contains("Diverged \u{b7} 2 behind, 1 local"), "{page}");
        assert!(page.contains("1 of 1 projects have updates"));
    }

    #[test]
    fn last_update_names_its_commit_range() {
        let now = OffsetDateTime::now_utc();
        let job = |before: &str, after: &str| Job {
            id: "r-1".into(),
            project: "r".into(),
            state: JobState::Succeeded,
            queued_at: now,
            started_at: Some(now),
            finished_at: Some(now),
            exit_code: Some(0),
            head_before: Some(before.into()),
            head_after: Some(after.into()),
            script: None,
            health: None,
            error: None,
        };
        let range = update_range(&job("26459c417", "ada6fabde"), Some("o/r"))
            .unwrap()
            .into_string();
        assert!(
            range.contains(
                "From <span class=\"mono\">26459c4</span> to <span class=\"mono\">ada6fab</span>"
            ),
            "{range}"
        );
        assert!(range.contains(r#"href="https://github.com/o/r/compare/26459c417...ada6fabde""#));
        let same = update_range(&job("aaa", "aaa"), None)
            .unwrap()
            .into_string();
        assert_eq!(same, "No new commits");
    }

    #[test]
    fn times_are_labelled_utc() {
        assert!(fmt_time(OffsetDateTime::now_utc()).ends_with(" UTC"));
        let old = OffsetDateTime::UNIX_EPOCH;
        assert_eq!(fmt_time(old), "1970-01-01 00:00 UTC");
    }
}
