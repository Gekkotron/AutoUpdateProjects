#!/usr/bin/env bash
# Update geekom-updater to the latest GitHub release (or --version vX.Y.Z).
# Everything lives in main() so the script survives `git pull` rewriting it.
set -euo pipefail

main() {
    cd "$(dirname "${BASH_SOURCE[0]}")"

    if ! git pull --ff-only; then
        echo "update.sh: 'git pull --ff-only' failed; resolve the checkout and retry." >&2
        exit 1
    fi

    local in_service=0
    if [ "${GEEKOM_UPDATER_JOB:-}" = "1" ] \
        || grep -q 'geekom-updater.service' /proc/self/cgroup 2>/dev/null; then
        in_service=1
    fi

    if [ "$in_service" -eq 1 ]; then
        # Restarting the unit would kill this job: install now, restart later,
        # from outside the unit's cgroup.
        ./install.sh --no-restart "$@"
        export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
        systemd-run --user --on-active=5s \
            --unit="geekom-updater-restart-$(date +%s)" \
            systemctl --user restart geekom-updater.service
        echo "Restart scheduled in about 5 seconds."
    else
        ./install.sh "$@"
    fi
}

main "$@"
