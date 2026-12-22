# geekom-updater

Gekkotron's small Rust service for a home Linux server. It runs per-project
update scripts (`update.sh`, or `tools/update.sh`) that already live in each
project's folder, and exposes that through:

- a REST API and an MCP endpoint (bearer token), so Claude can update a project
  right after a merge;
- a tiny admin web page (admin password), to see projects, start updates, read
  logs, and add, edit or remove projects.

It is meant to listen on the server's LAN address only, on a trusted home
network, and never to be reachable from the internet.

## Security model

- **Two credentials, two scopes.**
  - The **bearer token** (Claude, `curl`) can list projects, start an update and
    read a job. It can never change the project list: on the add/edit/remove
    routes it is redirected to the login page or refused.
  - The **admin password** (web page only) can do all of that plus add, edit and
    remove projects. It is stored as an argon2id hash.
- **Root containment.** A project folder must be a direct child of
  `projects_root` (symlink escapes are rejected).
- **Fixed script names.** Only `update.sh`, then `tools/update.sh`, relative to
  the project folder and executable, can ever run. There is no configurable
  command, and nothing from an HTTP request becomes part of a command line or a
  path except a project name looked up in the store.
- **Network.** Bind to the server's LAN address. Wildcard addresses (`0.0.0.0`,
  `::`) are refused. Reserve that address in your router's DHCP settings: if it
  changes, the service cannot bind. There is no TLS, so the token and the
  password cross the LAN in clear text. Keep the server on a network you trust,
  and never forward its port on the router. Only `GET /healthz` and the login
  page are open.

## Install and upgrade

On the server, as a normal user (not root), Linux x86_64 only:

The repository is private, so authenticate first with the GitHub CLI
(`gh auth login`), then clone and run the installer:

```sh
gh auth login
gh repo clone Gekkotron/AutoUpdateProjects
cd AutoUpdateProjects
./install.sh               # or: ./install.sh --version vX.Y.Z
```

The installer downloads the release with `gh release download` when `gh` is
authenticated as the user running it. Without `gh`, it falls back to the REST
API using the `GITHUB_TOKEN` environment variable (a token that can read the
repository's releases; `jq` or `python3` is needed to parse the response). The
token is passed to `curl` through a config file descriptor, never on the command
line.

The script:

1. downloads the static release binary (authenticated, see above) and verifies its SHA-256 checksum;
2. installs it atomically to `~/.local/bin/geekom-updater`;
3. on **first install only**, asks for `listen` and `projects_root`, writes
   `~/.config/geekom-updater/config.toml` and a random token file next to it
   (mode 600), then runs `geekom-updater set-password`;
4. installs and starts the systemd user unit
   `~/.config/systemd/user/geekom-updater.service` (restarts it on upgrade) and
   runs `loginctl enable-linger` so it survives logout;
5. runs `geekom-updater check` and prints the `claude mcp add` command. The
   token is never printed.

**To upgrade, run `install.sh` again** (or `./update.sh`). The config and token are never touched.
Releases are built by a tag-triggered workflow (`v*`), which attaches
`geekom-updater-x86_64-unknown-linux-musl.tar.gz` and its `.sha256` file.

To read or rotate the token, see [Getting the token](#getting-the-token).

## Updating geekom-updater itself

Register the checkout of this repository (a folder under `projects_root`) as a
project on the admin page, or run `./update.sh` by hand. The script does
`git pull --ff-only`, then runs `install.sh` (an upgrade: config and token are
untouched, no prompts). It moves to the **latest GitHub release**, not to
`main`: merging alone does nothing until a `v*` tag is pushed and the release
is built. `./update.sh --version vX.Y.Z` pins a release.

Because the repository is private, the user that runs the service needs:

- GitHub CLI access for the release download: `gh auth login` (recommended).
  Otherwise set `GITHUB_TOKEN` as an env value of the geekom-updater project on
  the web page. Jobs start with a cleared environment, so a variable set in the
  systemd unit never reaches `update.sh`; a project env value reaches only that
  project's script, and it is stored in `projects.json`;
- git access to pull the repository, for example `gh auth setup-git` or an SSH
  deploy key.

When it runs as a job of the service itself, the restart is deferred: the
script installs with `--no-restart`, then schedules the restart a few seconds
later with `systemd-run --user` (outside the service's process group), so the
job is recorded as succeeded before the service restarts.

## Configuration

`config.example.toml` documents every key: `listen`, `projects_root`,
`token_file`, `admin_password_hash`, `state_dir`, `keep_jobs` (per project) and
`path`. Pass another file with `geekom-updater --config <path> ...`.

## Commands

```text
geekom-updater [--config <path>] serve
geekom-updater [--config <path>] check
geekom-updater [--config <path>] set-password [--stdin]
```

- `serve` runs the service.
- `check` validates the config and the project list, then for each project
  checks the folder, an update script, `git fetch --dry-run` and `docker info`.
  It prints a line per check (a tick, a cross or `!`) and exits 1 on failure.
  Run it as the service user after install.
- `set-password` asks twice (or reads one line with `--stdin`). Minimum 12
  characters. It sets or replaces `admin_password_hash` in the config and keeps
  its comments. Restart the service afterwards.

## Adding a project on the admin page

Open `http://<server-lan-ip>:<port>/`, log in with the admin password, and
use the add form:

- **Name**: `^[a-z0-9-]{1,40}$`.
- **Folder**: a direct child of `projects_root`.
- **Repository**: `owner/name` (this is how Claude maps a merged repo to a
  project).

The update script is detected automatically (`update.sh`, then
`tools/update.sh`); the folder list shows which one each folder has. The page
also starts updates and shows job logs.

The repository name links to GitHub. The **Status** column compares the
checkout with its upstream branch: "Up to date", "Update available" with the
number of commits (linking to the GitHub comparison), "N commits not on GitHub"
when the checkout has local, unpushed commits, or "Diverged" when it has both
(a fast-forward update will then fail). Below it is the commit the checkout is
at. **Last update** shows the last job and the commits it moved through
("From 26459c4 to ada6fab"). The service runs `git fetch` in each
project every 15 minutes, and on **Check now**, so its git must be able to fetch
(as `geekom-updater check` verifies); otherwise the column shows `?`, with the
reason on hover. **Update all** queues the update script of every project; they
run one at a time, with this service's own project last, since its update
restarts the service.

**Auto-update** lets the service run a project's update script by itself. The
mode is **Off** (the default), **When new commits land**, or **Daily** at a given
time. A global default is set below the project list; each project follows it or
overrides it on its edit page. Only clean fast-forwards are updated: never a
checkout with local commits, or one whose check failed. A commit whose update
failed is not retried; the next commit is. Daily times are UTC, and only the
commits present at that time are installed. A time missed while the service was
down is not caught up (this memory is not saved, so after a restart a failed
commit may be tried once more). This service's own project is queued last.

Renaming a project fails any job still queued under the old name and leaves the
old name's job history unpruned.

## REST reference

All routes except `/healthz` need `Authorization: Bearer <token>`.

| Method and path | Result |
| --- | --- |
| `GET /api/projects` | Projects with `name`, `repo`, `dir`, `script`, `head`, `last_job`, `upstream`, `auto_update`, `auto_update_default`. |
| `POST /api/projects/{name}/update` | `202` with a Job (`id`, `state`, ...). |
| `POST /api/update-all` | `202` with a list of Jobs, one per project. |
| `GET /api/jobs/{id}?tail=N` | The Job plus `log_tail`. `tail` is 1..=2000, default 100. |
| `GET /healthz` | Open, no data. |

A Job has `state` (`queued`, `running`, `succeeded`, `failed`, `timed_out`),
`head_before`, `head_after`, `health`, `exit_code` and `error`.

```sh
curl -H "Authorization: Bearer $(cat <token-file>)" http://<server-lan-ip>:<port>/api/projects
```

## MCP setup

The endpoint is `/mcp`: MCP over Streamable HTTP, stateless (no session),
with JSON replies. It needs the same bearer token as the REST API; without it,
the reply is `401`. The server is named `geekom-updater` and tells the client
how to use it: list the projects, start an update, then poll the job until it
ends.

### Add it to Claude Code

On the machine running Claude Code, on the same network as the server:

```sh
claude mcp add --scope user --transport http geekom http://<server-lan-ip>:7878/mcp --header "Authorization: Bearer <token>"
```

See [Getting the token](#getting-the-token) for how to fill in `<token>`
without pasting it in a chat. `--scope user` makes the tools available in every
project.

Check it with `claude mcp list`: `geekom` should show as connected. A Claude
Code session started before the `add` does not see the tools; start a new one.

The server is reachable only from its LAN, so the Claude phone and web apps
cannot use it.

### Tools

The tools reply with the same JSON as the [REST routes](#rest-reference).

| Tool | Arguments | Reply |
| --- | --- | --- |
| `list_projects` | none | The projects, as `GET /api/projects`. Map a merged repository to a project with `repo`. |
| `update_project` | `project`: a name from `list_projects` | A Job, returned at once. If an update of that project is already queued or running, that job is returned. |
| `get_job` | `job_id`: from `update_project`; `tail_lines` (optional): log lines, default 100, max 2000 | The Job plus `log_tail`, as `GET /api/jobs/{id}`. |

An unknown project or job is a tool error (`unknown project: <name>`,
`unknown job: <id>`), not a protocol error, so Claude reads the message and
carries on. The tools cannot add, edit or remove projects: that stays on the
admin page.

## Getting the token

`install.sh` creates the bearer token on first install: 64 random hex
characters in `~/.config/geekom-updater/token`, mode 600, owned by the user
that runs the service. It is never printed. The `token_file` key in
`config.toml` says where it lives.

**Read it** on the server:

```sh
cat ~/.config/geekom-updater/token
```

**Register the MCP server without copying the token by hand.** On the machine
running Claude Code, with SSH access to the server, run the following. The
single quotes make `~` expand on the server, not locally.

```sh
claude mcp add --scope user --transport http geekom http://<server-lan-ip>:7878/mcp \
  --header "Authorization: Bearer $(ssh <user>@<server-lan-ip> 'cat ~/.config/geekom-updater/token')"
```

Claude Code stores the header in its own config, so treat that file like the
token. Never paste the token in a chat, an issue or a commit.

**Rotate it** on the server (it must be at least 32 characters; the file keeps
its mode 600):

```sh
openssl rand -hex 32 > ~/.config/geekom-updater/token
systemctl --user restart geekom-updater
```

Then update every client: `claude mcp remove geekom`, and run the
`claude mcp add` command above again.

## Claude's post-merge routine

After merging a batch of pull requests, follow these steps exactly:

1. Call `list_projects` and map each merged repository to a project name via
   the `repo` field. A merged repository with no matching project is skipped
   and mentioned in the report.
2. Call `update_project` once per affected project. If it returns an error,
   report it and continue with the other projects. If an update is already
   queued or running, the existing job is returned as-is: poll that job.
3. Poll `get_job` about every 10 seconds until the state is `succeeded`,
   `failed` or `timed_out`.
4. Report, per project: the state, HEAD before and after, the health result,
   and, on failure, the log tail.

## Development

```sh
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
```

CI also fails the build if tracked files contain private IPv4 ranges (the
192.168, 10.x and 172.16/12 blocks, and 100.64/10), home-server hostnames, or
absolute home folder paths for Linux or macOS users. It does not scan for tokens, so never commit one. Use
placeholders such as `<server-lan-ip>` and `<user>`.

## License

MIT, copyright Gekkotron.
