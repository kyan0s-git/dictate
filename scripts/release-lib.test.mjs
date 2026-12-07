import { test } from "node:test";
import assert from "node:assert/strict";
import { bump, changelog, getCargoWorkspaceVersion, levelFromCommits, setCargoLockVersions, setCargoWorkspaceVersion } from "./release-lib.mjs";

test("bump levels", () => {
  assert.equal(bump("0.1.0", "patch"), "0.1.1");
  assert.equal(bump("0.1.9", "minor"), "0.2.0");
  assert.equal(bump("1.4.2", "major"), "2.0.0");
  assert.equal(bump("0.1.0", "prerelease"), "0.1.1-beta.0");
  assert.equal(bump("0.1.1-beta.0", "prerelease"), "0.1.1-beta.1");
  assert.equal(bump("0.1.1-beta.3", "prerelease", "rc"), "0.1.1-rc.0");
  assert.equal(bump("0.1.1-beta.3", "release"), "0.1.1");
  assert.equal(bump("0.1.0", "current"), "0.1.0");
  assert.equal(bump("0.1.1-beta.3", "patch"), "0.1.1");
  assert.throws(() => bump("0.1.0", "release"));
  assert.throws(() => bump("banana", "patch"));
});

test("auto level from conventional commits", () => {
  const c = (subject, body = "") => ({ subject, body, hash: "0".repeat(64) });
  assert.equal(levelFromCommits([c("fix: a"), c("docs: b")], "0.3.0"), "patch");
  assert.equal(levelFromCommits([c("fix: a"), c("feat(ui): b")], "0.3.0"), "minor");
  assert.equal(levelFromCommits([c("feat!: drop x")], "1.3.0"), "major");
  assert.equal(levelFromCommits([c("fix: y", "BREAKING CHANGE: z")], "0.3.0"), "minor");
});

test("changelog groups by type and skips release commits", () => {
  const h = "a".repeat(64);
  const md = changelog("0.2.0", "2026-12-06", [
    { subject: "feat(asr): live captions", body: "", hash: h },
    { subject: "fix: stuck sessions", body: "", hash: h },
    { subject: "chore(release): v0.1.0", body: "", hash: h },
    { subject: "ci: tweak", body: "", hash: h },
    { subject: "Random message", body: "", hash: h },
  ]);
  assert.match(md, /^## 0\.2\.0 — 2026-12-06/);
  assert.match(md, /### Features\n\n- \*\*asr:\*\* live captions \(aaaaaaaaaa\)/);
  assert.match(md, /### Bug fixes\n\n- stuck sessions/);
  assert.match(md, /### Other changes\n\n- Random message/);
  assert.doesNotMatch(md, /tweak|v0\.1\.0/);
});

test("Cargo.toml and Cargo.lock edits touch only workspace versions", () => {
  const toml = '[package]\nversion = "9.9.9"\n\n[workspace.package]\nversion = "0.1.0"\nedition = "2021"\n\n[workspace.dependencies]\nserde = { version = "1" }\n';
  const out = setCargoWorkspaceVersion(toml, "0.2.0");
  assert.equal(getCargoWorkspaceVersion(out), "0.2.0");
  assert.match(out, /\[package\]\nversion = "9\.9\.9"/);
  const lock = '[[package]]\nname = "dictate-core"\nversion = "0.1.0"\n\n[[package]]\nname = "serde"\nversion = "0.1.0"\n';
  const l2 = setCargoLockVersions(lock, ["dictate-core"], "0.2.0");
  assert.match(l2, /name = "dictate-core"\nversion = "0\.2\.0"/);
  assert.match(l2, /name = "serde"\nversion = "0\.1\.0"/);
});
