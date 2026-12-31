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
# Once the installed app is checked, the build files and the dependencies the
# build downloaded into this checkout are deleted. If anything fails they
# stay, so a second try is quick. When there is nothing new, nothing happens.
#
# Options:
#   --no-pull          build the checkout as it is (default: git pull --ff-only)
#   --build-only       build the installer but do not install it
#   --bundle KIND      Linux: deb, rpm or appimage (default: from the system)
#   --dest DIR         macOS: where Dictate.app goes (default: /Applications,
#                      or ~/Applications if that is not writable)
#   --keep             keep the build files (the next upgrade is faster)
#   --force            build and install even if this version is installed
#   --allow-downgrade  install even if the installed version is newer
#   -h, --help         show this help
#
# Removing things (each step asks first; --yes answers yes, except for
# deleting the library, which always asks you to type DELETE):
#   --clean            delete this checkout's builds and downloaded
#                      dependencies (target/, node_modules/, sidecar
#                      builds, downloaded eval models): the checkout is as
#                      freshly cloned. The installed app is kept.
#   --uninstall        --clean, and remove the installed app, its caches,
#                      window state and permissions, and the Rust toolchain
#                      this project pinned (if it is not your default).
#                      Your library is kept.
#   --delete-library   with --uninstall: also delete the library (every
#                      recording, transcript and note, its backups and its
#                      key in the keychain). This cannot be undone.
#   --remove-checkout  with --uninstall: finally delete this source folder,
#                      this script included.
#   --yes              do not ask before each removal

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
IDENTIFIER="dev.dictate.app"
PROCESSES=(dictate-app dictate-worker dictate-llm-host dictate-ane)

PULL=1 INSTALL=1 KEEP=0 FORCE=0 BUNDLE="" DEST="" ALLOW_DOWNGRADE=0
MODE=upgrade DELETE_LIBRARY=0 REMOVE_CHECKOUT=0 YES=0
while [ $# -gt 0 ]; do
  case "$1" in
    --no-pull) PULL=0 ;;
    --build-only) INSTALL=0 ;;
    --bundle) BUNDLE="${2:-}"; shift ;;
    --dest) DEST="${2:-}"; shift ;;
    --keep) KEEP=1 ;;
    --force) FORCE=1 ;;
    --allow-downgrade) ALLOW_DOWNGRADE=1 ;;
    --clean) MODE=clean ;;
    --uninstall) MODE=uninstall ;;
    --delete-library) DELETE_LIBRARY=1 ;;
    --remove-checkout) REMOVE_CHECKOUT=1 ;;
    --yes|-y) YES=1 ;;
    -h|--help) sed -n '2,48p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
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

# ---- Removal: --clean and --uninstall ----------------------------------------
confirm() { # question -> 0 if yes
  [ "$YES" = 1 ] && return 0
  local a; read -r -p "$1 [y/N] " a </dev/tty || return 1
  case "$a" in y|Y|yes|YES) return 0 ;; *) return 1 ;; esac
}
size_of() { du -sh "$1" 2>/dev/null | cut -f1; }
remove_paths() { # label path... : remove what exists, after one question
  local label="$1"; shift
  local p existing=()
  for p in "$@"; do [ -e "$p" ] || [ -L "$p" ] && existing+=("$p"); done
  [ ${#existing[@]} -eq 0 ] && return 0
  echo "$label:"
  for p in "${existing[@]}"; do echo "  $p ($(size_of "$p"))"; done
  if confirm "Remove these?"; then
    for p in "${existing[@]}"; do rm -rf "$p"; done
    echo "  removed"
  else
    echo "  kept"
  fi
}

# What a build leaves in the checkout.
BUILD_FILES=(
  "$ROOT/target" "$ROOT/node_modules" "$ROOT/app/node_modules" "$ROOT/app/dist"
  "$ROOT/app/.svelte-kit" "$ROOT/app/src-tauri/binaries" "$ROOT/app/src-tauri/gen"
  "$ROOT/sidecars/dictate-ane/.build" "$ROOT/sidecars/dictate-ane/.swiftpm"
  "$ROOT/sidecars/dictate-ane/Package.resolved"
)

clean_checkout() {
  say "Cleaning the checkout (builds and downloaded dependencies)"
  local models=()
  if [ -d "$ROOT/models" ]; then
    while IFS= read -r -d '' d; do models+=("$d"); done \
      < <(find "$ROOT/models" -mindepth 1 -maxdepth 1 -type d ! -name manifest -print0)
  fi
  remove_paths "Build output and dependencies in $ROOT" \
    "${BUILD_FILES[@]}" ${models[@]+"${models[@]}"}
  remove_paths "Neural Engine check results" "$ROOT/mac-check"
  # A build may have added the helper to the release config; restore it.
  git -C "$ROOT" checkout -- app/src-tauri/tauri.release.conf.json 2>/dev/null || true
}

uninstall_app() {
  for p in "${PROCESSES[@]}"; do
    pgrep -x "$p" >/dev/null 2>&1 && die "Dictate is running. Quit it first, then run this again."
  done
  say "Removing the installed app"
  if [ "$OS" = Darwin ]; then
    remove_paths "The app" "/Applications/Dictate.app" "$HOME/Applications/Dictate.app"
    remove_paths "Caches, web view storage, window state and logs (not your library)" \
      "$HOME/Library/Caches/$IDENTIFIER" "$HOME/Library/WebKit/$IDENTIFIER" \
      "$HOME/Library/HTTPStorages/$IDENTIFIER" "$HOME/Library/Preferences/$IDENTIFIER.plist" \
      "$HOME/Library/Saved Application State/$IDENTIFIER.savedState" "$HOME/Library/Logs/$IDENTIFIER"
    if confirm "Reset Dictate's privacy permissions (microphone, screen and system audio recording)?"; then
      tccutil reset All "$IDENTIFIER" >/dev/null 2>&1 || true
      echo "  reset"
    fi
  else
    if have dpkg-query && dpkg-query -W dictate >/dev/null 2>&1; then
      confirm "Remove the dictate package (sudo apt-get remove dictate)?" && sudo apt-get remove -y dictate
    elif have rpm && rpm -q dictate >/dev/null 2>&1; then
      if confirm "Remove the dictate package?"; then
        if have dnf; then sudo dnf remove -y dictate
        elif have zypper; then sudo zypper --non-interactive remove dictate
        else sudo rpm -e dictate; fi
      fi
    fi
    remove_paths "The AppImage and its menu entry" \
      "$HOME/.local/bin/Dictate.AppImage" "$HOME/.local/bin/Dictate.AppImage.version" \
      "$HOME/.local/share/applications/dictate.desktop" "$HOME/.local/share/applications/dictate.png"
    remove_paths "Caches and window state (not your library)" \
      "${XDG_CACHE_HOME:-$HOME/.cache}/$IDENTIFIER" "${XDG_CONFIG_HOME:-$HOME/.config}/$IDENTIFIER"
  fi
}

delete_library() {
  [ -d "$DATA_DIR" ] || { echo "No library at $DATA_DIR."; return 0; }
  say "Deleting your library"
  echo "This deletes every recording, transcript, note, model, setting and backup in"
  echo "  $DATA_DIR ($(size_of "$DATA_DIR"))"
  echo "and the library's key in your keychain. It cannot be undone."
  local a; read -r -p "Type DELETE to delete it: " a </dev/tty || a=""
  if [ "$a" != DELETE ]; then echo "  kept"; return 0; fi
  rm -rf "$DATA_DIR"
  if [ "$OS" = Darwin ]; then
    security delete-generic-password -s "$IDENTIFIER" -a master >/dev/null 2>&1 || true
  elif have secret-tool; then
    secret-tool clear service "$IDENTIFIER" username master >/dev/null 2>&1 || true
  fi
  echo "  deleted"
}

remove_toolchain() {
  have rustup || return 0
  local pinned default
  pinned="$(sed -n 's/^channel *= *"\(.*\)"/\1/p' "$ROOT/rust-toolchain.toml" 2>/dev/null || true)"
  [ -n "$pinned" ] || return 0
  rustup toolchain list 2>/dev/null | grep -q "^$pinned" || return 0
  default="$(rustup default 2>/dev/null | cut -d' ' -f1)"
  case "$default" in "$pinned"*) return 0 ;; esac
  confirm "Remove the Rust $pinned toolchain this project pinned (your default, $default, stays)?" \
    && rustup toolchain uninstall "$pinned"
  return 0
}

if [ "$MODE" != upgrade ]; then
  if [ "$MODE" = clean ] && { [ "$DELETE_LIBRARY" = 1 ] || [ "$REMOVE_CHECKOUT" = 1 ]; }; then
    die "--delete-library and --remove-checkout go with --uninstall"
  fi
  if [ "$MODE" = uninstall ]; then uninstall_app; fi
  clean_checkout
  if [ "$MODE" = uninstall ]; then
    remove_toolchain
    if [ "$DELETE_LIBRARY" = 1 ]; then delete_library
    elif [ -d "$DATA_DIR" ]; then
      say "Your library is kept"
      echo "  $DATA_DIR"
      echo "  Reinstalling Dictate opens it again. To delete it, run with --uninstall --delete-library."
    fi
    if [ "$REMOVE_CHECKOUT" = 1 ]; then
      say "Removing the source folder"
      if [ -n "$(git -C "$ROOT" status --porcelain 2>/dev/null)" ]; then
        warn "$ROOT has changes that are not committed; they will be lost."
      fi
      if confirm "Delete $ROOT (this script included)?"; then
        cd "$(dirname "$ROOT")"
        rm -rf "$ROOT"
        echo "  removed. Dictate is gone from this computer."
        exit 0
      fi
      echo "  kept"
    fi
  fi
  say "Done"
  exit 0
fi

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

# Nothing to do if this very commit is what was installed last.
MARKER="$(git rev-parse --git-path setup-installed 2>/dev/null || true)"
COMMIT=""
if [ -n "$MARKER" ] && [ -z "$(git status --porcelain --untracked-files=no)" ]; then COMMIT="$(git rev-parse HEAD)"; fi
if [ "$INSTALL" = 1 ] && [ "$FORCE" = 0 ] && [ -n "$COMMIT" ] && [ "$OLD_VERSION" = "$NEW_VERSION" ] &&
  [ "$(cat "$MARKER" 2>/dev/null)" = "$COMMIT" ]; then
  say "Dictate is up to date"
  exit 0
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

# ---- 8. Check the installed app, then delete the build ---------------------------
say "Checking the installed app"
case "$BUNDLES" in
  app)
    codesign --verify --deep --strict "$TARGET" || die "the installed app is damaged. The build files are kept; run this again"
    [ "$(/usr/libexec/PlistBuddy -c 'Print CFBundleShortVersionString' "$TARGET/Contents/Info.plist")" = "$NEW_VERSION" ] ||
      die "the installed app is not version $NEW_VERSION. The build files are kept" ;;
  deb)
    [ "$(dpkg-query -W -f='${Version}' dictate)" = "$NEW_VERSION" ] && [ -z "$(dpkg --verify dictate)" ] ||
      die "the installed package is damaged or not version $NEW_VERSION. The build files are kept" ;;
  rpm)
    [ "$(rpm -q --qf '%{VERSION}' dictate)" = "$NEW_VERSION" ] && rpm -V dictate ||
      die "the installed package is damaged or not version $NEW_VERSION. The build files are kept" ;;
  appimage)
    cmp -s "$ARTIFACT" "$HOME/.local/bin/Dictate.AppImage" || die "the copy is not complete. The build files are kept" ;;
esac
if [ -n "$COMMIT" ]; then echo "$COMMIT" > "$MARKER"; fi
if [ "$KEEP" = 0 ]; then
  say "Deleting the build files and downloaded dependencies"
  freed="$(du -shc "${BUILD_FILES[@]}" 2>/dev/null | tail -n1 | cut -f1 || true)"
  rm -rf "${BUILD_FILES[@]}"
  echo "Freed $freed"
fi

say "Dictate $NEW_VERSION is installed"
echo "Your library: $DATA_DIR (unchanged)"
[ -n "$BACKUP" ] && echo "Database backup: $BACKUP"
echo "The library is upgraded the first time the new version opens it."
if [ "$OS" = Darwin ]; then
  echo "macOS may ask once whether Dictate can use its key in your keychain, because"
  echo "this build is signed on your Mac. Choose Always Allow."
fi
