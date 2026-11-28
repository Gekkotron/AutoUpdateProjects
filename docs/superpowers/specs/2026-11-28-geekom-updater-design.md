# GEEKOM updater — design

Date: 2026-11-28 · Author: Gekkotron

## Intent

After Claude merges a batch of PRs on one of Gekkotron's self-hosted projects
(Hoopoe, Nidoo, …), it must be able to roll the GEEKOM mini PC forward to the
new code, check that it worked, and report — **without ever holding SSH or any
general shell on the box**. Claude may only say "update project X" and read
what happened.

## Goals

- One trigger per project after a merge batch: `update(project)`.
- Claude can see whether the update succeeded, and read its log.
- The same core reachable two ways: an **MCP endpoint** (Claude Code tool) and
  a plain **REST API** (`curl`, scripts, future use).
- Projects are defined by **folder + repository**, managed from a **very small
  web page** on the GEEKOM that also shows status and logs and has an Update
  button.

## Non-goals

- Knowing *how* to update a project. Each project already ships its own update
  script (Hoopoe `update.sh` / `update-release.sh`, Nidoo `tools/update.sh`);
  the service only runs it.
- Automatic triggering (webhooks, polling, timers). Updates happen only when
  asked.
- Rollback, multi-host, a styled or
  JS-framework UI (the page is deliberately tiny).

Self-update is handled by the repo's own `update.sh`: it pulls, then runs
`install.sh` to move to the latest GitHub release (a pushed `v*` tag, not
`main`). The service can be registered as a project of itself. When the script
runs inside the service (the unit's cgroup, or `GEEKOM_UPDATER_JOB=1`, which
the runner sets on every job), it uses `install.sh --no-restart` and schedules
the restart with `systemd-run --user --on-active=5s`, outside the cgroup, so
the job finishes as succeeded before the service restarts.

## Anti-goals (failure even if it "works")

- Any way to run a command, path or argument the owner didn't set up. API/MCP
  callers pick a project **name** from the allowlist; nothing in a request is
  ever interpolated into a command line.
- **Claude's token able to change the project list.** Only the admin (web
  page, own password) adds/edits/removes projects; the API/MCP token can only
  list, update and read jobs.
- A project folder outside the configured `projects_root`.
- Reachable from the public internet, or callable without credentials.
- Hostnames, IPs, tokens or real paths committed to the repo (keep it free of
  these even though the repository is private).

## Constraints

- Docker never runs on the Mac; everything Docker-related happens on the
  GEEKOM (Linux x86_64, Tailscale installed).
- Update scripts take seconds (Hoopoe release pull) to many minutes (Nidoo
  source build), so a trigger must not block until completion.
- Scripts call `docker compose` and `git pull`, so they must run as the user
  who owns the checkouts and is in the `docker` group — not root.
- Repo attribution: Gekkotron only. Cargo target dir is the shared
  `$DEV_SCRATCH` one — no per-repo override.

## Approaches considered

| | Approach | Trade-off | Verdict |
|---|---|---|---|
| **A** | Small Rust service on the GEEKOM (systemd), allowlisted projects, token auth, MCP + REST over HTTP | One more tiny service to run; exactly scoped | **Chosen** |
| B | GitHub Actions self-hosted runner + `workflow_dispatch` deploy workflows, triggered with `gh workflow run` | Nothing to write, logs in GitHub; but one runner per personal repo, and a self-hosted runner on public repos is a standing risk if a workflow ever runs on fork PRs | Rejected |
| C | Timer on the GEEKOM running the scripts every N minutes | Simplest; but can fire mid-batch, and Claude can't see results | Rejected |

## Design

### Shape

One binary, `geekom-updater` (crate in this repo), run as a systemd **user**
service of the account owning the project checkouts. It serves HTTP on a
configured address (intended: the GEEKOM's Tailscale IP only), with:

- `POST /mcp` — MCP over Streamable HTTP (Rust `rmcp` SDK on `axum`).
- `/api/...` — REST, same operations (bearer token).
- `/` — the small web page (admin session).

All are thin adapters over one core (`Registry` + `JobRunner`).

### Service config (`~/.config/geekom-updater/config.toml`, never committed)

Hand-edited, rarely changes:

```toml
listen = "<tailscale-ip>:7878"
projects_root = "/home/<user>/projects"          # every project folder must be a direct child
token_file = "~/.config/geekom-updater/token"   # Claude/API token, 0600, one line
admin_password_hash = "$argon2id$..."            # set by `geekom-updater set-password`
state_dir = "~/.local/state/geekom-updater"     # projects.json, job logs + history
keep_jobs = 20                                   # per project
path = "~/.local/bin:/usr/local/bin:/usr/bin:/bin"
```

### Projects (`state_dir/projects.json`, managed by the web page)

A project is **folder + repository**, plus optional fields:

| Field | Set from | Notes |
|---|---|---|
| `name` | page (default: lowercased folder name) | `[a-z0-9-]+`, unique; what Claude passes to `update_project` |
| `repo` | page | `owner/name`; lets Claude map a merged PR to a project |
| `dir` | page: dropdown of direct sub-folders of `projects_root` | canonicalized; rejected if it escapes `projects_root` (symlinks included) |
| `timeout_minutes` | page (default 30) | |
| `health_url` | page (optional) | must be `http(s)://127.0.0.1` / `localhost` — the box only probes itself |
| `env` | page (optional key/value list) | passed to the script |

The script is **never typed in**: the service uses the first of
`./update.sh`, `./tools/update.sh` that exists and is executable in `dir`,
resolved when the job starts. The page shows which one it found (or "no
update script — can't save"). Changes apply immediately, no restart.

The repo ships `config.example.toml` with placeholders only.

### Web page

Server-rendered HTML embedded in the binary, one small CSS block, a few lines
of vanilla JS only to poll a running job's log. Screens:

```
 GEEKOM updater                                    [+ Add project] [Log out]
 hoopoe  Gekkotron/Hoopoe  ~/projects/Hoopoe  ✔ 14:02  a1b2c3→d4e5f6  [Update] [Log] [Edit] [Remove]
 nidoo   Gekkotron/Nidoo   ~/projects/Nidoo   ⟳ running 3m                     [Update] [Log] [Edit] [Remove]
```

- **List** (above): projects, last job state/time, HEAD before→after.
- **Add / Edit**: repository, folder dropdown, name, timeout, health URL, env;
  shows the detected update script.
- **Log**: a job's log, auto-refreshing while running; links to the last
  `keep_jobs` jobs of that project.
- **Login**: one admin password (argon2id hash in config, set with
  `geekom-updater set-password` on the box). Session = random id in an
  `HttpOnly; SameSite=Strict` cookie, held in memory (restart = log in again),
  12 h expiry. Every POST also checks `Origin` matches the host (CSRF).
  Failed logins are rate-limited (e.g. 5/min).

### Operations

| Operation | MCP tool | REST | Behaviour |
|---|---|---|---|
| List projects | `list_projects` | `GET /api/projects` | name, repo, last job id/state/time, current git HEAD of `dir` |
| Start update | `update_project {project}` | `POST /api/projects/{name}/update` | Returns a job id immediately. If a job for that project is already queued/running, returns that job instead of starting another. |
| Job status | `get_job {job_id, tail_lines?}` | `GET /api/jobs/{id}?tail=N` | state, start/end, exit code, git HEAD before/after, health result, last N log lines (default 100) |

Job states: `queued → running → succeeded | failed | timed_out`. Runs are
**serialized globally** (one update on the box at a time) so two big Docker
builds never compete; other requests queue.

A job: record `git rev-parse HEAD` in `dir` → spawn `command` (argv, no shell,
cwd `dir`, stdout+stderr merged to `state_dir/jobs/<id>.log`, inherited env +
`PATH`) → kill the process group on timeout → record exit code and HEAD after
→ if `health_url` is set and the script succeeded, poll it (GET, 2xx) for up
to 2 minutes; failing health marks the job `failed`. Job metadata persists as
JSON next to the log so history survives a service restart; a job found
`running` at startup is marked `failed` ("interrupted").

### Auth & exposure

- Two credentials, two scopes:
  - **Token** (Claude, `curl`): `Authorization: Bearer <token>` on `/mcp` and
    `/api/*`; can list projects, start updates, read jobs. **Cannot** touch the
    project list.
  - **Admin session** (web page): everything the token can, plus add / edit /
    remove projects.
  Constant-time compares; 401 otherwise. `GET /healthz` (no data) and the
  login page are the only open routes.
- Bound to the Tailscale address, not `0.0.0.0`. No TLS in-process — the
  tailnet already encrypts.
- Mac side: `claude mcp add --transport http geekom http://<tailscale-host>:7878/mcp --header "Authorization: Bearer <token>"` (user scope). The token is provided by Gekkotron, never pasted in chat.

### Claude's post-merge routine (documented in README)

1. After the merge batch, map merged repos → project names via
   `list_projects` (`repo` field).
2. `update_project` once per affected project.
3. Poll `get_job` until terminal; report state, HEAD before→after, health,
   and the log tail on failure.

### Install / delivery

- `install.sh` (run once on the GEEKOM by Gekkotron): place binary in
  `~/.local/bin`, write example config + random token if absent, prompt for
  the admin password (`set-password`) on first install, install and enable
  the systemd user unit, `loginctl enable-linger`.
- Binary: static x86_64 Linux build from GitHub releases (see "Decided by Gekkotron").

### Testing

- Unit: config parsing/validation (unknown project, relative dir, empty argv),
  auth middleware, job state machine with fake commands (`true`, `false`,
  `sleep` for timeout, a script printing lines for log tail), dedupe of
  concurrent update requests, restart recovery.
- Integration: start the server on localhost with a temp config, drive both
  REST and MCP (`tools/list`, `tools/call`) end to end.
- Web: login/logout, session expiry, CSRF `Origin` check, add/edit/remove
  through the page, folder outside `projects_root` (incl. symlink escape)
  rejected, and **the bearer token gets 401/403 on every project-mutation
  route**.

## Settled after builder check

- **Scripts pull their own code.** Hoopoe `update.sh`, `update-release.sh`
  and Nidoo `tools/update.sh` all start with `git pull`, so the service never
  syncs git itself — it only runs `command`.
- **Environment (Claude's call).** A systemd user unit gets a minimal env, so:
  config gains a global `path` (prepended to `PATH`, default
  `~/.local/bin:/usr/local/bin:/usr/bin:/bin`) and an optional per-project
  `env` table. Commands are still argv with no shell. Both projects build
  inside Docker, so no host toolchain is needed; `git pull` needs only the
  checkout's existing remote credentials (an SSH remote must use a key that
  works without an agent, or switch to HTTPS).
- **`geekom-updater check` (Claude's call).** A subcommand run once after
  install, as the service user: validates config and `projects.json`, then for each project checks
  `dir` exists, `git fetch --dry-run` works, `docker info` works, and
  an update script is found. Catches env problems before the first real
  update.
- **Health check (Claude's call).** `health_url` stays optional per project;
  if set, a failed health check after a successful script marks the job
  `failed` (no auto-remediation; the log + health error are reported). Nidoo's
  hub URL is added from the page if it has one.
- **Boot ordering (Claude's call).** Unit has
  `After=network-online.target tailscaled.service`, `Wants=` the same, and the
  binary retries binding the listen address for up to 5 minutes before
  exiting; `Restart=on-failure` covers the rest.
- **MCP transport (Claude's call).** `rmcp` Streamable HTTP server in
  stateless mode with JSON responses, accepting what Claude Code's HTTP
  client sends. Verified end to end by running the service locally on the
  Mac against a dummy project and adding it with `claude mcp add`.
- **Token (Claude's call).** Read once at startup; rotate by editing the file
  and `systemctl --user restart geekom-updater`.
- **No cancel in v1 (Claude's call).** `timeout_minutes` per project bounds a
  hung build; a `cancel_job` tool can be added later.

## Left to the builder

Crate layout, exact `rmcp` / `axum` versions, job id format, JSON field names,
log rotation details, poll interval for health.

## Decided by Gekkotron

1. **Hoopoe runs the source build on the GEEKOM**, so its `command` is
   `["./update.sh"]`. Every merged PR goes live after an update.
2. **Delivery is a GitHub release.** The repo is **private**
   (`Gekkotron/AutoUpdateProjects`). A tag-triggered workflow builds a static
   `x86_64-unknown-linux-musl` binary and attaches it to the GitHub release.
   `install.sh` on the GEEKOM downloads the latest release (or a pinned
   `--version`) with `gh release download` (gh authenticated as the service
   user), falling back to `GITHUB_TOKEN` through the REST API, then installs or
   upgrades the binary and the unit. Upgrading means running `install.sh`
   again. The repo contains no hostnames, IPs or tokens: CI checks this with the
   same grep used in the other repos.
