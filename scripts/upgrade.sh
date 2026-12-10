#!/usr/bin/env bash
# Build Dictate from this checkout and install or upgrade it (macOS, Linux).
#
#   scripts/upgrade.sh [options]
#
# Your library is never touched. Recordings, transcripts, notes, models and
# settings live in Dictate's data folder, not in the app:
#   macOS  ~/Library/Application Support/dev.dictate.app
#   Linux  ${XDG_DATA_HOME:-~/.local/share}/dev.dictate.app
# Installing a new build replaces only the app. Before it does, this script
# copies the database and key file into the data folder's
# backups/pre-upgrade-<old>-to-<new>-<time>/ folder, and the new version
# upgrades the database in place the first time it opens it.
#
# Options:
#   --no-pull          build the checkout as it is (default: git pull --ff-only)
#   --build-only       build the installer but do not install it
#   --bundle KIND      Linux: deb, rpm or appimage (default: from the system)
#   --dest DIR         macOS: where Dictate.app goes (default: /Applications,
#                      or ~/Applications if that is not writable)
#   --allow-downgrade  install even if the installed version is newer
#   -h, --help         show this help

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
IDENTIFIER="dev.dictate.app"
PROCESSES=(dictate-app dictate-worker dictate-llm-host dictate-ane)

PULL=1 INSTALL=1 BUNDLE="" DEST="" ALLOW_DOWNGRADE=0
while [ $# -gt 0 ]; do
  case "$1" in
    --no-pull) PULL=0 ;;
    --build-only) INSTALL=0 ;;
    --bundle) BUNDLE="${2:-}"; shift ;;
    --dest) DEST="${2:-}"; shift ;;
    --allow-downgrade) ALLOW_DOWNGRADE=1 ;;
    -h|--help) sed -n '2,25p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "Unknown option: $1 (see --help)" >&2; exit 2 ;;
  esac
  shift
done

say()  { printf '\n==> %s\n' "$*"; }
warn() { printf 'warning: %s\n' "$*" >&2; }
die()  { printf 'error: %s\n' "$*" >&2; exit 1; }
have() { command -v "$1" >/dev/null 2>&1; }

OS="$(uname -s)"
case "$OS" in
  Darwin) DATA_DIR="$HOME/Library/Application Support/$IDENTIFIER" ;;
  Linux)  DATA_DIR="${XDG_DATA_HOME:-$HOME/.local/share}/$IDENTIFIER" ;;
  *) die "this script is for macOS and Linux; on Windows use scripts/upgrade.ps1" ;;
esac

# Compare dotted versions: prints -1, 0 or 1. Pre-release suffixes are ignored.
vercmp() {
  local i a b x y
  IFS=. read -ra x <<< "${1%%[-+~]*}"
  IFS=. read -ra y <<< "${2%%[-+~]*}"
  for i in 0 1 2; do
    a=$((10#${x[i]:-0})) b=$((10#${y[i]:-0}))
    if [ "$a" -lt "$b" ]; then echo -1; return; fi
    if [ "$a" -gt "$b" ]; then echo 1; return; fi
  done
  echo 0
}

# ---- 1. Prerequisites -------------------------------------------------------
say "Checking build tools"
missing=()
for t in git cargo rustup node npm cmake; do have "$t" || missing+=("$t"); done
if [ ${#missing[@]} -gt 0 ]; then
  echo "Missing: ${missing[*]}"
  echo "  Rust:  https://rustup.rs   Node 22+: https://nodejs.org   CMake: your package manager"
  [ "$OS" = Darwin ] && echo "  On macOS also run: xcode-select --install"
  exit 1
fi
node_major="$(node -p 'process.versions.node.split(".")[0]')"
[ "$node_major" -ge 22 ] || die "Node 22 or newer is needed (found $(node -v))"
if [ "$OS" = Linux ] && have pkg-config; then
  for pc in webkit2gtk-4.1 alsa librsvg-2.0; do
    pkg-config --exists "$pc" || {
      echo "Missing system libraries. On Debian or Ubuntu:"
      echo "  sudo apt-get install libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev libasound2-dev patchelf"
      exit 1
    }
  done
fi
if [ "$OS" = Darwin ] && [ "$(uname -m)" = arm64 ] && ! have swift; then
  warn "Swift not found: the Neural Engine helper is skipped and Dictate transcribes on the CPU."
fi

# ---- 2. Dictate must not be running ----------------------------------------
running=()
for p in "${PROCESSES[@]}"; do pgrep -x "$p" >/dev/null 2>&1 && running+=("$p"); done
if [ ${#running[@]} -gt 0 ] && [ "$INSTALL" = 1 ]; then
  die "Dictate is running (${running[*]}). Quit it (and let any recording finish) first, then run this again."
fi

# ---- 3. Update the source ---------------------------------------------------
cd "$ROOT"
if [ "$PULL" = 1 ]; then
  if [ -n "$(git status --porcelain --untracked-files=no)" ]; then
    warn "the checkout has local changes; building it as it is (no git pull)."
  elif git rev-parse --abbrev-ref --symbolic-full-name '@{u}' >/dev/null 2>&1; then
    say "Updating the source (git pull --ff-only)"
    git pull --ff-only || die "git pull failed; fix the checkout or run with --no-pull"
  else
    warn "this branch has no upstream; building it as it is."
  fi
fi

NEW_VERSION="$(node -p 'require("./app/src-tauri/tauri.conf.json").version')"

# ---- 4. Installed version ---------------------------------------------------
OLD_VERSION=""
if [ "$OS" = Darwin ]; then
  if [ -z "$DEST" ]; then
    if [ -w /Applications ]; then DEST=/Applications; else DEST="$HOME/Applications"; fi
  fi
  for d in "$DEST" /Applications "$HOME/Applications"; do
    plist="$d/Dictate.app/Contents/Info.plist"
    if [ -f "$plist" ]; then
      OLD_VERSION="$(/usr/libexec/PlistBuddy -c 'Print CFBundleShortVersionString' "$plist" 2>/dev/null || true)"
      break
    fi
  done
else
  if [ -z "$BUNDLE" ]; then
    if have dpkg && have apt-get; then BUNDLE=deb
    elif have rpm && { have dnf || have zypper || have yum; }; then BUNDLE=rpm
    else BUNDLE=appimage; fi
  fi
  case "$BUNDLE" in deb|rpm|appimage) ;; *) die "--bundle must be deb, rpm or appimage" ;; esac
  if have dpkg-query; then
    OLD_VERSION="$(dpkg-query -W -f='${Version}' dictate 2>/dev/null || true)"
  fi
  if [ -z "$OLD_VERSION" ] && have rpm; then
    OLD_VERSION="$(rpm -q --qf '%{VERSION}' dictate 2>/dev/null | grep -E '^[0-9]' || true)"
  fi
  if [ -z "$OLD_VERSION" ] && [ -f "$HOME/.local/bin/Dictate.AppImage.version" ]; then
    OLD_VERSION="$(cat "$HOME/.local/bin/Dictate.AppImage.version")"
  fi
fi

if [ -n "$OLD_VERSION" ]; then
  echo "Installed: Dictate $OLD_VERSION   This checkout: Dictate $NEW_VERSION"
  if [ "$(vercmp "$OLD_VERSION" "$NEW_VERSION")" = 1 ] && [ "$ALLOW_DOWNGRADE" = 0 ] && [ "$INSTALL" = 1 ]; then
    die "the installed version is newer. Its library may use a database layout this older build cannot read. Run with --allow-downgrade only if you are sure."
  fi
else
  echo "No installed Dictate found; this checkout is Dictate $NEW_VERSION."
fi

# ---- 5. Build -----------------------------------------------------------------
say "Installing frontend dependencies"
(cd app && npm ci --no-audit --no-fund)

say "Building the worker and the notes model host (this takes a while the first time)"
RELEASE_CONF="app/src-tauri/tauri.release.conf.json"
CONF_BACKUP="$(mktemp)"
LOCAL_DIR="$(mktemp -d)"
LOCAL_CONF="$LOCAL_DIR/local.conf.json"
cp "$RELEASE_CONF" "$CONF_BACKUP"
cleanup() {
  # build-sidecars.mjs adds the Neural Engine helper to the release config
  # for this build only; put the committed file back.
  cp "$CONF_BACKUP" "$RELEASE_CONF" 2>/dev/null || true
  rm -rf "$CONF_BACKUP" "$LOCAL_DIR"
}
trap cleanup EXIT
node scripts/build-sidecars.mjs --profile release

# Local builds have no updater signing key, so skip the updater artifacts.
echo '{ "bundle": { "createUpdaterArtifacts": false } }' > "$LOCAL_CONF"

say "Building the app"
if [ "$OS" = Darwin ]; then BUNDLES=app; else BUNDLES="$BUNDLE"; fi
(cd app && npx tauri build --bundles "$BUNDLES" \
  --config src-tauri/tauri.release.conf.json --config "$LOCAL_CONF")

BUNDLE_DIR="$ROOT/target/release/bundle"
case "$BUNDLES" in
  app)      ARTIFACT="$BUNDLE_DIR/macos/Dictate.app" ;;
  deb)      ARTIFACT="$(ls -t "$BUNDLE_DIR"/deb/*.deb 2>/dev/null | head -n1)" ;;
  rpm)      ARTIFACT="$(ls -t "$BUNDLE_DIR"/rpm/*.rpm 2>/dev/null | head -n1)" ;;
  appimage) ARTIFACT="$(ls -t "$BUNDLE_DIR"/appimage/*.AppImage 2>/dev/null | head -n1)" ;;
esac
[ -n "${ARTIFACT:-}" ] && [ -e "$ARTIFACT" ] || die "the build finished but no $BUNDLES bundle was found in $BUNDLE_DIR"
echo "Built: $ARTIFACT"

if [ "$INSTALL" = 0 ]; then
  say "Done (build only). Nothing was installed."
  exit 0
fi

# Check again: the build takes long enough for someone to open the app.
for p in "${PROCESSES[@]}"; do
  pgrep -x "$p" >/dev/null 2>&1 && die "Dictate was opened during the build. Quit it and run this again (add --no-pull; the build is cached)."
done

# ---- 6. Back up the library database and key ---------------------------------
BACKUP=""
if [ -d "$DATA_DIR" ]; then
  say "Backing up your library database"
  BACKUP="$DATA_DIR/backups/pre-upgrade-${OLD_VERSION:-unknown}-to-$NEW_VERSION-$(date +%Y%m%d-%H%M%S)"
  mkdir -p "$BACKUP"
  # Top-level files only: the database (with its -wal/-shm journal), the
  # wrapped key and small state files. Audio and models are not copied:
  # nothing in an upgrade writes to them.
  found=0
  while IFS= read -r -d '' f; do
    cp -p "$f" "$BACKUP/"
    cmp -s "$f" "$BACKUP/$(basename "$f")" || die "backup of $(basename "$f") did not verify; nothing was installed"
    found=1
  done < <(find "$DATA_DIR" -mindepth 1 -maxdepth 1 -type f -print0)
  if [ "$found" = 0 ]; then rmdir "$BACKUP"; BACKUP=""; echo "Nothing to back up yet."
  else echo "Saved to: $BACKUP"; fi
fi

# ---- 7. Install ------------------------------------------------------------------
say "Installing Dictate $NEW_VERSION"
if [ "$OS" = Darwin ]; then
  mkdir -p "$DEST"
  # An unsigned local build still needs a valid (ad-hoc) signature to run on
  # Apple Silicon.
  if ! codesign --verify --deep --strict "$ARTIFACT" >/dev/null 2>&1; then
    codesign --force --deep --sign - "$ARTIFACT"
  fi
  TARGET="$DEST/Dictate.app"
  STAGE="$DEST/.Dictate.app.new"
  OLD="$DEST/.Dictate.app.old"
  rm -rf "$STAGE" "$OLD"
  ditto "$ARTIFACT" "$STAGE"
  # Swap in place so a failure never leaves you without an app.
  if [ -d "$TARGET" ]; then mv "$TARGET" "$OLD"; fi
  if mv "$STAGE" "$TARGET"; then
    rm -rf "$OLD"
  else
    [ -d "$OLD" ] && mv "$OLD" "$TARGET"
    die "could not move the new app into $DEST; the old one is back in place"
  fi
  echo "Installed: $TARGET"
else
  case "$BUNDLE" in
    deb)
      sudo apt-get install -y --allow-downgrades "$ARTIFACT" ;;
    rpm)
      if have dnf; then sudo dnf install -y "$ARTIFACT"
      elif have zypper; then sudo zypper --non-interactive install --allow-unsigned-rpm "$ARTIFACT"
      else sudo rpm -U --oldpackage "$ARTIFACT"; fi ;;
    appimage)
      mkdir -p "$HOME/.local/bin" "$HOME/.local/share/applications"
      install -m 755 "$ARTIFACT" "$HOME/.local/bin/Dictate.AppImage.new"
      mv -f "$HOME/.local/bin/Dictate.AppImage.new" "$HOME/.local/bin/Dictate.AppImage"
      echo "$NEW_VERSION" > "$HOME/.local/bin/Dictate.AppImage.version"
      icon="$ROOT/app/src-tauri/icons/128x128.png"
      install -m 644 "$icon" "$HOME/.local/share/applications/dictate.png"
      cat > "$HOME/.local/share/applications/dictate.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Dictate
Comment=Private, local transcription and notes
Exec=$HOME/.local/bin/Dictate.AppImage
Icon=$HOME/.local/share/applications/dictate.png
Categories=Office;AudioVideo;
Terminal=false
EOF
      echo "Installed: $HOME/.local/bin/Dictate.AppImage" ;;
  esac
fi

say "Dictate $NEW_VERSION is installed"
echo "Your library: $DATA_DIR (unchanged)"
[ -n "$BACKUP" ] && echo "Database backup: $BACKUP"
echo "The library is upgraded the first time the new version opens it."
if [ "$OS" = Darwin ]; then
  echo "macOS may ask once whether Dictate can use its key in your keychain, because"
  echo "this build is signed on your Mac. Choose Always Allow."
fi
