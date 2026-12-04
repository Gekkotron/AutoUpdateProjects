#!/usr/bin/env bash
# Install or upgrade geekom-updater on the server (Linux x86_64, as a normal user).
# Run it again to upgrade: the config and token are left untouched.
set -euo pipefail

REPO="Gekkotron/AutoUpdateProjects"
ASSET="geekom-updater-x86_64-unknown-linux-musl.tar.gz"

usage() {
    cat <<'EOF'
Usage: install.sh [--version vX.Y.Z] [--no-restart] [--help]

Installs (or upgrades) geekom-updater as a systemd user service.
  --version vX.Y.Z   install that release instead of the latest one
  --no-restart       install and daemon-reload, but do not start or restart the service
  --help             show this help
EOF
}

version=""
no_restart=0
while [ $# -gt 0 ]; do
    case "$1" in
        --version)
            [ $# -ge 2 ] || { echo "--version needs a value" >&2; exit 2; }
            version="$2"
            shift 2
            ;;
        --no-restart)
            no_restart=1
            shift
            ;;
        --help | -h)
            usage
            exit 0
            ;;
        *)
            echo "Unknown argument: $1" >&2
            usage >&2
            exit 2
            ;;
    esac
done

if [ -n "$version" ] && ! [[ "$version" =~ ^v[0-9]+\.[0-9]+\.[0-9]+([-.][0-9A-Za-z.]+)?$ ]]; then
    echo "Invalid version '$version' (expected vX.Y.Z)" >&2
    exit 2
fi

if [ "$(id -u)" -eq 0 ]; then
    echo "Do not run as root: this installs a systemd user service." >&2
    exit 1
fi

if [ "$(uname -sm)" != "Linux x86_64" ]; then
    echo "Unsupported platform '$(uname -sm)': only Linux x86_64 is built." >&2
    exit 1
fi

for tool in tar sha256sum systemctl; do
    command -v "$tool" >/dev/null 2>&1 || { echo "Missing required tool: $tool" >&2; exit 1; }
done

BIN_DIR="$HOME/.local/bin"
BIN="$BIN_DIR/geekom-updater"
CONFIG_DIR="$HOME/.config/geekom-updater"
CONFIG="$CONFIG_DIR/config.toml"
TOKEN_FILE="$CONFIG_DIR/token"
STATE_DIR="$HOME/.local/state/geekom-updater"
UNIT_DIR="$HOME/.config/systemd/user"
UNIT="$UNIT_DIR/geekom-updater.service"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

# The repository is private: fetch the release assets with an authenticated
# gh, or with GITHUB_TOKEN through the REST API. Nothing here ever prints the
# token or puts it on a command line.
api_get() { # api_get <url> <accept> <output file>; token goes through --config, not argv
    curl -fsSL --connect-timeout 20 --max-time 600 \
        --config <(printf 'header = "Authorization: Bearer %s"\n' "$GITHUB_TOKEN") \
        -H "Accept: $2" -o "$3" "$1"
}

json_asset_id() { # json_asset_id <release json file> <asset name> -> echoes the asset id
    if command -v jq >/dev/null 2>&1; then
        jq -r --arg n "$2" '.assets[] | select(.name == $n) | .id' "$1"
    elif command -v python3 >/dev/null 2>&1; then
        python3 -I -c '
import json, sys
for a in json.load(open(sys.argv[1])).get("assets", []):
    if a.get("name") == sys.argv[2]:
        print(a["id"])
        break
' "$1" "$2"
    else
        echo "Need jq or python3 to read the GitHub API response." >&2
        return 1
    fi
}

download_assets() {
    if command -v gh >/dev/null 2>&1 && gh auth status --hostname github.com >/dev/null 2>&1; then
        gh release download ${version:+"$version"} --repo "$REPO" \
            --pattern "$ASSET" --pattern "$ASSET.sha256" --dir "$tmp"
    elif [ -n "${GITHUB_TOKEN:-}" ]; then
        command -v curl >/dev/null 2>&1 || { echo "Missing required tool: curl" >&2; return 1; }
        if ! command -v jq >/dev/null 2>&1 && ! command -v python3 >/dev/null 2>&1; then
            echo "Need jq or python3 to read the GitHub API response." >&2
            return 1
        fi
        local url="https://api.github.com/repos/$REPO/releases/latest"
        [ -z "$version" ] || url="https://api.github.com/repos/$REPO/releases/tags/$version"
        api_get "$url" "application/vnd.github+json" "$tmp/release.json" \
            || { echo "Could not read the release metadata (check the token and --version)." >&2; return 1; }
        local name id
        for name in "$ASSET" "$ASSET.sha256"; do
            id="$(json_asset_id "$tmp/release.json" "$name")" || return 1
            [ -n "$id" ] || { echo "Release has no asset named $name." >&2; return 1; }
            api_get "https://api.github.com/repos/$REPO/releases/assets/$id" \
                "application/octet-stream" "$tmp/$name" \
                || { echo "Download of $name failed." >&2; return 1; }
        done
    else
        cat >&2 <<EOF
Cannot download the release: $REPO is a private repository.
Run 'gh auth login' once as the user that runs the service (or set GITHUB_TOKEN
to a token that can read the repository's releases), then run this script again.
EOF
        return 1
    fi
}

echo "Downloading $ASSET ${version:+($version)}..."
download_assets || { echo "Download failed." >&2; exit 1; }
(cd "$tmp" && sha256sum -c "$ASSET.sha256")
tar -C "$tmp" -xzf "$tmp/$ASSET" geekom-updater

# Atomic install: write next to the destination, then rename over it.
mkdir -p "$BIN_DIR"
cp "$tmp/geekom-updater" "$BIN_DIR/.geekom-updater.new"
chmod 755 "$BIN_DIR/.geekom-updater.new"
mv -f "$BIN_DIR/.geekom-updater.new" "$BIN"
echo "Installed $BIN"

# Embedded template: keep the keys in sync with config.example.toml.
config_template() {
    cat <<'EOF'
# geekom-updater service configuration.
# Replace the <placeholders> before use. install.sh does this on first install.

# Address to bind: the server's LAN address and a port. Reserve that address
# in the router's DHCP settings. Never use 0.0.0.0 (refused), and never forward
# the port: there is no TLS, so keep the service on a trusted home network.
listen = "<server-lan-ip>:7878"

# Folder that contains every project folder. Must exist. Projects added on the
# admin page must be direct children of this folder.
projects_root = "<projects-root>"

# File holding the bearer token (at least 32 characters). Rotate by editing it
# and running: systemctl --user restart geekom-updater
token_file = "<token-file>"

# argon2id hash of the admin password. Do not write it by hand: run
#   geekom-updater set-password
# which appends or replaces this key (comments are kept). Without it, web
# login is disabled; the bearer token still works for REST and MCP.
# admin_password_hash = "<password-hash>"

# Where jobs and projects.json are stored. Created if missing.
state_dir = "<state-dir>"

# Number of finished jobs to keep, per project.
keep_jobs = 20

# PATH given to update scripts. "~" is expanded per segment.
path = "~/.local/bin:/usr/local/bin:/usr/bin:/bin"
EOF
}

unit_file() {
    cat <<'EOF'
[Unit]
Description=geekom-updater (runs allowlisted project update scripts)
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
ExecStart=%h/.local/bin/geekom-updater serve
Environment=RUST_LOG=info
Restart=on-failure
RestartSec=10

[Install]
WantedBy=default.target
EOF
}

# Prompt on the terminal even when the script itself is piped into bash.
ask() { # ask <prompt> <default> -> echoes the answer
    local answer=""
    if [ -r /dev/tty ]; then
        read -r -p "$1 [$2]: " answer </dev/tty || true
    fi
    echo "${answer:-$2}"
}

mkdir -p "$CONFIG_DIR" "$STATE_DIR"
chmod 700 "$CONFIG_DIR"

# Each first-install step is idempotent on its own, so a re-run after a
# partial failure completes what is missing. Token first, config last.
if [ ! -s "$TOKEN_FILE" ]; then
    token_tmp="$(umask 077; mktemp "$CONFIG_DIR/.token.XXXXXX")"
    if command -v openssl >/dev/null 2>&1; then
        openssl rand -hex 32 > "$token_tmp"
    else
        od -An -tx1 -N32 /dev/urandom | tr -d ' \n' > "$token_tmp"
    fi
    if [ "$(wc -c < "$token_tmp")" -lt 32 ]; then
        rm -f "$token_tmp"
        echo "Failed to generate a token." >&2
        exit 1
    fi
    chmod 600 "$token_tmp"
    mv -f "$token_tmp" "$TOKEN_FILE"
    echo "Wrote $TOKEN_FILE"
fi

if [ ! -f "$CONFIG" ]; then
    default_listen="<server-lan-ip>:7878"
    if command -v ip >/dev/null 2>&1; then
        # The source address of the default route is this machine's LAN address.
        lan_ip="$(ip -4 route get 1.1.1.1 2>/dev/null | sed -n 's/.* src \([0-9.]*\).*/\1/p' | head -1 || true)"
        [ -n "$lan_ip" ] && default_listen="$lan_ip:7878"
    fi
    listen="$(ask "Listen address (host:port)" "$default_listen")"
    projects_root="$(ask "Projects root folder (absolute path)" "$HOME/projects")"

    case "$listen" in *'<'* | '') echo "A real listen address is required." >&2; exit 1 ;; esac
    case "$projects_root" in
        /*) ;;
        *) echo "projects_root must be an absolute path." >&2; exit 1 ;;
    esac
    bad_chars="\"\\"
    case "$projects_root$listen" in
        *["$bad_chars"]*) echo 'Quotes and backslashes are not allowed in these values.' >&2; exit 1 ;;
    esac

    content="$(config_template)"
    content="${content//\"<server-lan-ip>:7878\"/\"$listen\"}"
    content="${content//<projects-root>/$projects_root}"
    content="${content//<token-file>/$TOKEN_FILE}"
    content="${content//<state-dir>/$STATE_DIR}"
    config_tmp="$(umask 077; mktemp "$CONFIG_DIR/.config.XXXXXX")"
    printf '%s\n' "$content" > "$config_tmp"
    mv -f "$config_tmp" "$CONFIG"
    echo "Wrote $CONFIG"
else
    echo "Existing config found at $CONFIG: left untouched."
fi

if ! grep -q '^admin_password_hash' "$CONFIG"; then
    if [ -t 0 ] || (exec </dev/tty) 2>/dev/null; then
        echo "Set the admin password for the web page (min 12 characters)."
        "$BIN" set-password || echo "WARNING: set-password failed; re-run install.sh or '$BIN set-password'." >&2
    else
        echo "WARNING: no admin password set and no terminal available; run '$BIN set-password' later." >&2
    fi
fi

mkdir -p "$UNIT_DIR"
unit_file > "$UNIT.new"
mv -f "$UNIT.new" "$UNIT"

if [ "$(loginctl show-user "$USER" -p Linger --value 2>/dev/null || true)" != "yes" ]; then
    loginctl enable-linger "$USER" \
        || echo "WARNING: 'loginctl enable-linger' failed; the service may stop when you log out." >&2
fi

if [ -z "${XDG_RUNTIME_DIR:-}" ]; then
    XDG_RUNTIME_DIR="/run/user/$(id -u)"
    export XDG_RUNTIME_DIR
fi
if systemctl --user show-environment >/dev/null 2>&1; then
    systemctl --user daemon-reload
    if [ "$no_restart" -eq 1 ]; then
        echo "restart skipped (--no-restart)"
    elif systemctl --user is-active --quiet geekom-updater.service; then
        systemctl --user restart geekom-updater.service
        echo "Service restarted."
    else
        systemctl --user enable --now geekom-updater.service
        echo "Service enabled and started."
    fi
else
    cat >&2 <<EOF

The systemd user bus is not reachable from this session (su, sudo -u, or an
SSH session without a user manager). The binary, config and unit are installed.
Log in directly as $USER (or reconnect) and run:
  systemctl --user daemon-reload
  systemctl --user enable --now geekom-updater.service
  $BIN check
EOF
    exit 0
fi

echo
echo "Running: geekom-updater check"
"$BIN" check || echo "WARNING: check reported problems (see above). The install itself is complete." >&2

port="$(sed -n 's/^listen *= *"[^"]*:\([0-9][0-9]*\)".*/\1/p' "$CONFIG" | head -1)"
echo
echo "Done. Add the server to Claude Code on your own machine:"
echo "  claude mcp add --scope user --transport http geekom http://<server-lan-ip>:${port:-7878}/mcp --header \"Authorization: Bearer <token>\""
echo "Replace <server-lan-ip> with the address in listen above, and <token> with the contents of:"
echo "  $TOKEN_FILE"
