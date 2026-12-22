#!/usr/bin/env bash
# Removes Snowy and puts back the shortcut settings it changed.
# Settings and the activity log are kept unless you pass --purge.
set -euo pipefail

BIN="$HOME/.local/bin/snowy"
[ -x "$BIN" ] || BIN="$(command -v snowy || true)"
[ -n "$BIN" ] || { echo "Snowy is not installed."; exit 0; }
"$BIN" quit >/dev/null 2>&1 || true
"$BIN" setup --undo
if [ "$BIN" = "$HOME/.local/bin/snowy" ]; then rm -f "$BIN"; else echo "Now remove the package: sudo apt remove snowy"; fi
if [ "${1:-}" = "--purge" ]; then
  rm -rf "${XDG_CONFIG_HOME:-$HOME/.config}/snowy" "${XDG_STATE_HOME:-$HOME/.local/state}/snowy"
fi
echo "Snowy has been removed."
