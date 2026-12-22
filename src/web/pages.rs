//! HTML templates. Every dynamic value goes through maud's escaping.

use maud::{DOCTYPE, Markup, html};
use time::OffsetDateTime;
use time::macros::format_description;

use crate::api::ProjectView;
use crate::jobs::{Job, JobState};

const STYLE: &str = "body{font-family:system-ui,sans-serif;margin:2rem auto;max-width:64rem;padding:0 1rem}\
table{border-collapse:collapse;width:100%}td,th{border-bottom:1px solid #ccc;padding:.4rem;text-align:left;vertical-align:middle}\
form.inline{display:inline}label{display:block;margin:.6rem 0 .2rem}input[type=text],input[type=password],select,textarea{width:100%;max-width:32rem;padding:.3rem}\
.err{color:#b00020;font-weight:bold}pre{background:#111;color:#eee;padding:1rem;overflow:auto;white-space:pre-wrap}\
.muted{color:#666}nav a{margin-right:1rem}\
footer{margin-top:3rem;padding-top:.6rem;border-top:1px solid #ccc;font-size:.85rem;color:#666}\
.badge{display:inline-block;padding:.1rem .45rem;border-radius:.6rem;font-size:.85em}.warn{background:#fff3cd;color:#7a4b00}.ok{background:#e6f4ea;color:#1e6b34}\
.toolbar{margin:1rem 0}.toolbar form{margin-right:.5rem}.checked{font-size:.8em}";

/// Values shown in the add/edit form (also what the user last submitted).
#[derive(Default, Clone)]
pub struct FormValues {
    pub repo: String,
    pub folder: String,
    pub name: String,
    pub timeout_minutes: String,
    pub health_url: String,
    pub env: String,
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

fn heads(j: &Job) -> Option<String> {
    match (&j.head_before, &j.head_after) {
        (Some(a), Some(b)) => Some(format!("{}\u{2192}{}", short(a), short(b))),
        _ => None,
    }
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
                style { (maud::PreEscaped(STYLE)) }
            }
            body {
                @if logged_in {
                    nav {
                        a href="/" { "Projects" }
                        a href="/projects/new" { "Add project" }
                        form.inline method="post" action="/logout" { button { "Log out" } }
                    }
                }
                h1 { (title) }
                (body)
                // Logged-in pages only, so the login page doesn't tell the LAN the version.
                @if logged_in {
                    footer { "geekom-updater v" (env!("CARGO_PKG_VERSION")) }
                }
            }
        }
    }
}

pub fn disabled() -> Markup {
    layout(
        "Web login disabled",
        false,
        html! { p { "Web login disabled \u{2014} run `geekom-updater set-password`" } },
    )
}

pub fn login(error: Option<&str>) -> Markup {
    layout(
        "Log in",
        false,
        html! {
            @if let Some(e) = error { p.err { (e) } }
            form method="post" action="/login" {
                label for="password" { "Admin password" }
                input type="password" id="password" name="password" autofocus;
                p { button { "Log in" } }
            }
        },
    )
}

/// "Status" cell: how far the checkout is behind its upstream branch.
fn status(v: &ProjectView) -> Markup {
    let Some(u) = &v.upstream else {
        return html! { span.muted { "checking\u{2026}" } };
    };
    html! {
        @match u.behind {
            Some(0) => span.badge.ok { "Up to date" },
            Some(n) => {
                @let badge = html! {
                    span.badge.warn {
                        "Update available \u{b7} " (n) @if n == 1 { " commit" } @else { " commits" }
                    }
                };
                @if let (Some(head), Some(upstream_head)) = (&v.head, &u.upstream_head) {
                    a href={"https://github.com/" (v.repo) "/compare/" (head) "..." (upstream_head)}
                        target="_blank" rel="noopener noreferrer" { (badge) }
                } @else { (badge) }
            }
            None => span.muted title=[u.error.as_deref()] { "?" },
        }
        div.muted.checked { "checked " (fmt_time(u.checked_at)) }
    }
}

pub fn list(views: &[ProjectView]) -> Markup {
    let outdated = views
        .iter()
        .filter(|v| v.upstream.as_ref().and_then(|u| u.behind) > Some(0))
        .count();
    layout(
        "Projects",
        true,
        html! {
            @if views.is_empty() {
                p.muted { "No projects yet." }
            } @else {
                div.toolbar {
                    form.inline method="post" action="/update-all" onsubmit="return confirm('Run the update script of every project?')" { button { "Update all" } }
                    form.inline method="post" action="/check-updates" { button { "Check now" } }
                    @if outdated > 0 {
                        span.muted { (outdated) " of " (views.len()) " projects have updates" }
                    }
                }
            }
            table {
                tr { th { "Name" } th { "Repo" } th { "Folder" } th { "Last update" } th { "Commits" } th { "Status" } th { "Actions" } }
                @for v in views {
                    @let folder = std::path::Path::new(&v.dir).file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
                    tr {
                        td { (v.name) }
                        td { a href={"https://github.com/" (v.repo)} target="_blank" rel="noopener noreferrer" { (v.repo) } }
                        td { (folder) }
                        td {
                            @if let Some(j) = &v.last_job {
                                a href={"/projects/" (v.name) "/log?job=" (j.id)} { (state_label(j.state)) }
                                " " (fmt_time(job_time(j)))
                            } @else { span.muted { "never" } }
                        }
                        td { @if let Some(h) = v.last_job.as_ref().and_then(heads) { (h) } }
                        td { (status(v)) }
                        td {
                            form.inline method="post" action={"/projects/" (v.name) "/update"} { button { "Update" } }
                            " " a href={"/projects/" (v.name) "/log"} { "Log" }
                            " " a href={"/projects/" (v.name) "/edit"} { "Edit" }
                            " " form.inline method="post" action={"/projects/" (v.name) "/remove"} onsubmit="return confirm('Remove this project?')" { button { "Remove" } }
                        }
                    }
                }
            }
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
    pub error: Option<&'a str>,
}

pub fn form(p: &FormPage) -> Markup {
    let action = match p.editing {
        Some(n) => format!("/projects/{n}/edit"),
        None => "/projects".to_string(),
    };
    let v = p.values;
    layout(
        if p.editing.is_some() {
            "Edit project"
        } else {
            "Add project"
        },
        true,
        html! {
            @if let Some(e) = p.error { p.err { (e) } }
            form method="post" action=(action) {
                label for="repo" { "Repository (owner/name)" }
                input type="text" id="repo" name="repo" value=(v.repo);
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
                label for="name" { "Name (optional)" }
                input type="text" id="name" name="name" value=(v.name);
                label for="timeout_minutes" { "Timeout in minutes (optional)" }
                input type="text" id="timeout_minutes" name="timeout_minutes" value=(v.timeout_minutes);
                label for="health_url" { "Health URL (optional)" }
                input type="text" id="health_url" name="health_url" value=(v.health_url);
                label for="env" { "Environment (KEY=value per line)" }
                textarea id="env" name="env" rows="5" { (v.env) }
                p.muted {
                    "Update script: "
                    @if p.editing.is_some() {
                        @if let Some(s) = &p.script { "./" (s) " \u{2714}" } @else { "none found" }
                    } @else { "detected after you pick a folder (checked on save)" }
                }
                p { button { "Save" } }
            }
        },
    )
}

pub fn log(project: &str, job: Option<&Job>, text: &str, history: &[Job]) -> Markup {
    layout(
        "Log",
        true,
        html! {
            p { "Project: " a href="/" { (project) } }
            @if let Some(j) = job {
                p { "State: " b id="state" { (state_label(j.state)) } " " span.muted { (fmt_time(job_time(j))) } }
                @if let Some(e) = &j.error { p.err { (e) } }
                pre id="log" data-url={"/projects/" (project) "/log.txt?job=" (j.id)}
                    data-active=(is_active(j.state)) { (text) }
                @if is_active(j.state) {
                    script { (maud::PreEscaped(POLL_JS)) }
                }
            } @else { p.muted { "No job yet." } }
            h2 { "History" }
            ul {
                @for h in history {
                    li { a href={"/projects/" (project) "/log?job=" (h.id)} { (h.id) } " " (state_label(h.state)) }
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

    fn view(behind: u32) -> ProjectView {
        ProjectView {
            name: "r".into(),
            repo: "o/r".into(),
            dir: "r".into(),
            script: None,
            head: Some("aaa".into()),
            last_job: None,
            upstream: Some(Upstream {
                behind: Some(behind),
                upstream_head: Some("bbb".into()),
                error: None,
                checked_at: OffsetDateTime::now_utc(),
                fetched_at: None,
            }),
        }
    }

    #[test]
    fn list_links_repo_and_labels_status() {
        let page = list(&[view(2)]).into_string();
        assert!(page.contains(r#"href="https://github.com/o/r""#));
        assert!(page.contains("Update available \u{b7} 2 commits"));
        assert!(page.contains(r#"href="https://github.com/o/r/compare/aaa...bbb""#));
        assert!(page.contains("1 of 1 projects have updates"));

        let page = list(&[view(0)]).into_string();
        assert!(page.contains("Up to date"));
        assert!(!page.contains("Update available"));
    }

    #[test]
    fn times_are_labelled_utc() {
        assert!(fmt_time(OffsetDateTime::now_utc()).ends_with(" UTC"));
        let old = OffsetDateTime::UNIX_EPOCH;
        assert_eq!(fmt_time(old), "1970-01-01 00:00 UTC");
    }
}
