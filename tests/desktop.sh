#!/usr/bin/env bash
# Runs Snowy in a window with its own X server, home folder, settings and message bus, so that trying
# things out cannot touch your real desktop. Needs Xephyr, dbus-run-session and a window manager.
#   tests/desktop.sh BINARY [COMMAND...]     without a command it stays open until Ctrl+C
# Inside, HOME is a temporary folder which is deleted at the end. Voice is off. SIGN_IN=yes lets the
# engine use your real sign-in, and so your plan; otherwise only instant commands work.
set -euo pipefail
bin="$(realpath "$1")"; shift
n=20; while [ -e "/tmp/.X11-unix/X$n" ]; do n=$((n + 1)); done
for wm in openbox metacity xfwm4 marco muffin; do command -v "$wm" >/dev/null && break; done
box="$(mktemp -d)"; real="$HOME"; xserver=
trap 'kill $xserver 2>/dev/null || true; rm -rf "$box"' EXIT
mkdir -p "$box"/home/.config/snowy "$box"/home/.local/bin "$box/run"; chmod 700 "$box/run"
ln -s "$XDG_RUNTIME_DIR/systemd" "$box/run/systemd"   # commands run in systemd scopes
ln -s "$bin" "$box/home/.local/bin/snowy"
echo '{"voice": false}' > "$box/home/.config/snowy/config.json"
if [ "${SIGN_IN:-no}" = yes ]; then
  printf '#!/bin/sh\nunset XDG_CONFIG_HOME XDG_STATE_HOME XDG_DATA_HOME\nHOME=%q exec %q "$@"\n' "$real" "$(command -v claude)" > "$box/home/.local/bin/claude"
  chmod +x "$box/home/.local/bin/claude"
fi
Xephyr ":$n" -screen 1280x800 -ac 2>/dev/null & xserver=$!
for _ in $(seq 50); do [ -e "/tmp/.X11-unix/X$n" ] && break; sleep .1; done
export HOME="$box/home" XDG_RUNTIME_DIR="$box/run" XDG_CONFIG_HOME="$box/home/.config" XDG_STATE_HOME="$box/home/.local/state"
export XDG_DATA_HOME="$box/home/.local/share" GSETTINGS_BACKEND=memory DISPLAY=":$n" GDK_BACKEND=x11 PATH="$box/home/.local/bin:$PATH" WM="$wm"
unset WAYLAND_DISPLAY
cd "$HOME"
dbus-run-session -- bash -c '
  "$WM" 2>/dev/null & sleep .5
  SNOWY_TRACE=1 snowy idle & sleep 1
  if [ $# -gt 0 ]; then "$@"; else echo "Snowy is running on $DISPLAY. Ctrl+C ends it."; snowy toggle; wait; fi
  code=$?; snowy quit; exit $code' - "$@"
