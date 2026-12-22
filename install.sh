#!/usr/bin/env bash
# Installs Snowy for the current user. No root needed.
#   curl -fsSL https://raw.githubusercontent.com/parthibdebnath/snowy/main/install.sh | bash
# Options: --source      build from this checkout instead of downloading
#          --no-voice    leave out speech recognition (520 MB download)
#          --no-shortcut leave the desktop's shortcuts alone
set -euo pipefail

main() {
  local version="${SNOWY_VERSION:-1.0.0-beta.1}" bin="$HOME/.local/bin/snowy" source=no options=() tool new
  for a in "$@"; do
    case "$a" in
      --source) source=yes ;;
      --no-voice|--no-shortcut) options+=("$a") ;;
      *) echo "Unknown option: $a" >&2; exit 2 ;;
    esac
  done
  if [ "$(uname -s)-$(uname -m)" != Linux-x86_64 ]; then
    echo "Snowy runs on 64-bit Intel and AMD computers with Linux. This one is $(uname -s) $(uname -m)." >&2; exit 1
  fi

  tmp="$(mktemp -d)"
  trap 'rm -rf "$tmp"' EXIT
  if [ "$source" = yes ]; then
    local root; root="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
    export PATH="$HOME/.cargo/bin:$PATH"
    for tool in cargo cc; do command -v "$tool" >/dev/null || { echo "Building needs $tool." >&2; exit 1; }; done
    cargo build --release --locked --manifest-path "$root/Cargo.toml"
    new="${CARGO_TARGET_DIR:-$root/target}/release/snowy"
  else
    for tool in curl tar sha256sum; do command -v "$tool" >/dev/null || { echo "Installing needs $tool." >&2; exit 1; }; done
    local name="snowy-$version-linux-x86_64" from="${SNOWY_DOWNLOADS:-https://github.com/parthibdebnath/snowy/releases/download/v$version}"
    echo "Downloading Snowy $version."
    curl -fL --retry 3 --no-progress-meter -o "$tmp/$name.tar.gz" "$from/$name.tar.gz"
    curl -fL --retry 3 --no-progress-meter -o "$tmp/SHA256SUMS" "$from/SHA256SUMS"
    (cd "$tmp" && grep " $name.tar.gz\$" SHA256SUMS | sha256sum --quiet --check -) || { echo "The download does not match its checksum." >&2; exit 1; }
    tar xzf "$tmp/$name.tar.gz" -C "$tmp"
    new="$tmp/$name/snowy"
  fi
  "$new" version >/dev/null || { echo "Snowy does not run here. It needs glibc 2.35 or later (Ubuntu 22.04, Debian 12, Fedora 36)." >&2; exit 1; }

  mkdir -p "$(dirname "$bin")"
  [ -x "$bin" ] && "$bin" quit >/dev/null 2>&1 || true
  install -m 755 "$new" "$bin.new"
  mv -f "$bin.new" "$bin"
  echo "Installed $bin"
  # What is missing is listed by setup, and does not undo the installation.
  "$bin" setup "${options[@]}" || true
  case ":$PATH:" in *":$HOME/.local/bin:"*) ;; *) echo; echo "Add ~/.local/bin to your PATH to use the snowy command in a terminal." ;; esac
}

main "$@"
