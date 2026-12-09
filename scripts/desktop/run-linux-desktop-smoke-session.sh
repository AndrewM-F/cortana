#!/usr/bin/env bash
# Simulate a logged-in native desktop with a disposable, real Secret Service.
set -euo pipefail
set +x
[ "$#" -gt 0 ] || { echo "Expected a smoke command" >&2; exit 1; }
session=$(mktemp -d)
trap 'rm -rf -- "$session"' EXIT
mkdir -m 700 "$session/home" "$session/runtime" "$session/config" "$session/data" "$session/cache"
# Expansion belongs to the private child shell.
# shellcheck disable=SC2016
env -u GNOME_KEYRING_CONTROL -u SSH_AUTH_SOCK \
  HOME="$session/home" XDG_RUNTIME_DIR="$session/runtime" XDG_CONFIG_HOME="$session/config" \
  XDG_DATA_HOME="$session/data" XDG_CACHE_HOME="$session/cache" \
  xvfb-run -a dbus-run-session -- bash -euo pipefail -c '
    openssl rand -hex 32 | timeout 12 gnome-keyring-daemon --unlock --components=secrets >/dev/null
    # Check the same real service the bridge uses. The fresh keyring contains only this
    # synthetic probe, which is removed before launching the app; do not log its value.
    probe="$(openssl rand -hex 16)"
    printf "%s" "$probe" | timeout 10 secret-tool store --label="Disposable Cortana proof" adea-cortana-smoke ready
    test "$(timeout 10 secret-tool lookup adea-cortana-smoke ready)" = "$probe"
    timeout 10 secret-tool clear adea-cortana-smoke ready
    unset probe
    echo "Disposable Secret Service verified"
    exec "$@"
  ' linux-desktop-smoke "$@"
