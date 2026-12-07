# Releasing Dictate

Releases are cut by GitHub Actions. You never edit version numbers by hand.

## Cutting a release

1. Open **Actions → Release → Run workflow**, on the branch you release from (normally `main`).
2. Choose the bump:
   - `auto` (default): from [Conventional Commits](https://www.conventionalcommits.org) since the last `v*` tag. `feat` gives minor, `fix`/`perf` give patch, and `!` or `BREAKING CHANGE` gives major. Before 1.0, a breaking change gives minor.
   - `patch`, `minor`, `major`: forced.
   - `prerelease`: `0.3.0 → 0.3.1-beta.0 → 0.3.1-beta.1` (the identifier comes from `preid`, e.g. `rc`).
   - `release`: drops the pre-release suffix (`0.3.1-rc.2 → 0.3.1`).
   - `current`: first release only (no `v*` tag yet). Tags the version already in the files, e.g. `v0.1.0`, and keeps a hand-written changelog section for it.
3. Keep **draft** ticked to review the release before it goes public; untick it to publish as soon as the builds finish.

The workflow then:

1. **Bump** (`release.yml`). Runs `scripts/bump-version.mjs`, which updates `Cargo.toml`, `Cargo.lock`, `app/package.json`, `app/package-lock.json` and `app/src-tauri/tauri.conf.json`, and prepends a section to `CHANGELOG.md`. It commits `chore(release): vX.Y.Z`, creates an annotated tag and pushes both in one atomic push.
2. **Build** (`release-build.yml`, called directly, because tags pushed with `GITHUB_TOKEN` do not trigger workflows):
   - It creates a draft GitHub release, with notes taken from the changelog.
   - On Linux x86-64, Windows x86-64, and macOS arm64 and x86-64, it builds the two sidecars with `scripts/build-sidecars.mjs`, then the app with `tauri-apps/tauri-action`, and uploads the installers, their `.sig` files and `latest.json`.
   - It attaches CycloneDX SBOMs (Rust and npm) and `SHA256SUMS` covering every asset.
   - It publishes the release unless a draft was requested.

You can also push a `v*` tag yourself, or run **Release build** by hand with an existing tag, to rebuild a release. Either way the release stays a draft.

To preview a bump locally without writing anything:

```bash
node scripts/bump-version.mjs --level auto --dry-run
```

## One-time setup

### Updater signing (required for auto-update)

```bash
cd app && npx tauri signer generate -w ~/.tauri/dictate.key
```

| Where | Name | Value |
|---|---|---|
| Repository **variable** | `TAURI_UPDATER_PUBKEY` | the public key printed by the command |
| Secret | `TAURI_SIGNING_PRIVATE_KEY` | contents of `~/.tauri/dictate.key` |
| Secret | `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` | its password |

`scripts/prepare-release-config.mjs` writes the public key into `tauri.conf.json` at build time; the committed file holds a placeholder. Without the key and the secret, the build still succeeds but produces no updater artifacts, so those installs never auto-update; the workflow prints a warning. **Back up the private key**: losing it means existing installs can never be updated.

The updater endpoint is `releases/latest/download/latest.json`. GitHub serves "latest" only for a **published, non-pre-release** release, so drafts and pre-releases are not offered to existing users.

### macOS signing and notarisation (optional)

Without these secrets the macOS builds are unsigned, and Gatekeeper blocks them on first launch.

`APPLE_CERTIFICATE` (base64 of the .p12), `APPLE_CERTIFICATE_PASSWORD`, `APPLE_SIGNING_IDENTITY`, `APPLE_ID`, `APPLE_PASSWORD` (an app-specific password), `APPLE_TEAM_ID`.

### Windows code signing (optional)

Not wired yet: unsigned installers trigger SmartScreen. To sign, add `bundle.windows.signCommand` (for example Azure Trusted Signing) to `tauri.release.conf.json` along with its secrets.

## Things specific to this repository

- **SHA-256 object format.** `actions/checkout` creates a SHA-1 repository and cannot fetch this one, so every job clones with plain `git init --object-format=sha256` plus a fetch, authenticated with the job's token.
- **Two sidecars, two cargo builds.** `dictate-worker` (ONNX Runtime via sherpa-onnx) and `dictate-llm-host` (llama.cpp) must be built in separate `cargo` invocations. Building them together unifies features and links llama.cpp into the worker, which corrupts the heap. See [ADR 0001](adr/0001-llm-sidecar.md).
- **Sidecar names.** Tauri expects `app/src-tauri/binaries/<name>-<target-triple>[.exe]`; `build-sidecars.mjs` produces exactly that, and `tauri.release.conf.json` lists both in `externalBin`.

## Before the first public release

- Configure the updater key (above). The committed placeholder cannot verify anything.
- Calibrate the hardware tier thresholds ([BENCHMARKS.md](BENCHMARKS.md)).
- Complete the model licence review ([compliance/MODEL_LICENSES.md](compliance/MODEL_LICENSES.md)), in particular the CC-BY-4.0 attribution for Parakeet.
- Test recording on real audio hardware on each OS.
