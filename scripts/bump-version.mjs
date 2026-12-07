#!/usr/bin/env node
// Bump the version everywhere it lives, and write the changelog.
//
//   node scripts/bump-version.mjs --level auto|patch|minor|major|prerelease|release
//                                 [--preid beta] [--notes-out FILE] [--dry-run]
//
// Files: Cargo.toml ([workspace.package]), Cargo.lock (workspace crates),
// app/package.json, app/package-lock.json, app/src-tauri/tauri.conf.json,
// CHANGELOG.md. Uses only the git CLI (works with SHA-256 repositories).

import { execFileSync } from "node:child_process";
import { appendFileSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { bump, changelog, getCargoWorkspaceVersion, levelFromCommits, setCargoLockVersions, setCargoWorkspaceVersion } from "./release-lib.mjs";

const root = join(import.meta.dirname, "..");
const args = process.argv.slice(2);
const opt = (name, dflt) => {
  const i = args.indexOf(`--${name}`);
  return i >= 0 ? args[i + 1] : dflt;
};
const level = opt("level", "auto");
const preid = opt("preid", "beta");
const notesOut = opt("notes-out", null);
const dryRun = args.includes("--dry-run");

const git = (...a) => execFileSync("git", a, { cwd: root, encoding: "utf8", stdio: ["ignore", "pipe", "ignore"] }).trim();
const read = (p) => readFileSync(join(root, p), "utf8");
const write = (p, s) => (dryRun ? console.log(`[dry-run] would write ${p}`) : writeFileSync(join(root, p), s));

const cargoToml = read("Cargo.toml");
const current = getCargoWorkspaceVersion(cargoToml);

let lastTag = null;
try {
  lastTag = git("describe", "--tags", "--abbrev=0", "--match", "v[0-9]*");
} catch {
  lastTag = null;
}
const range = lastTag ? [`${lastTag}..HEAD`] : ["HEAD"];
const raw = git("log", "--no-merges", "--format=%H%x1f%s%x1f%b%x1e", ...range);
const commits = raw
  .split("\x1e")
  .map((r) => r.trim())
  .filter(Boolean)
  .map((r) => {
    const [hash, subject, body] = r.split("\x1f");
    return { hash, subject: subject ?? "", body: body ?? "" };
  })
  .filter((c) => !/^chore\(release\)/.test(c.subject));

if (level === "auto" && commits.length === 0) {
  console.error(`Nothing to release: no commits since ${lastTag}.`);
  process.exit(2);
}
if (level === "current" && lastTag) {
  console.error(`"current" is only for the first release; ${lastTag} already exists.`);
  process.exit(2);
}
const effective = level === "auto" ? levelFromCommits(commits, current) : level;
const next = bump(current, effective, preid);
const tag = `v${next}`;
try {
  git("rev-parse", "-q", "--verify", `refs/tags/${tag}`);
  console.error(`Tag ${tag} already exists.`);
  process.exit(3);
} catch {
  /* tag is free */
}

// Cargo (read the workspace crates BEFORE rewriting Cargo.toml)
const unchanged = next === current;
const meta = JSON.parse(execFileSync("cargo", ["metadata", "--no-deps", "--format-version", "1"], { cwd: root, encoding: "utf8" }));
const names = meta.packages.filter((p) => p.version === current).map((p) => p.name);
if (!unchanged) {
  write("Cargo.toml", setCargoWorkspaceVersion(cargoToml, next));
  const cargoLock = setCargoLockVersions(read("Cargo.lock"), names, next);
  if (names.length === 0 || cargoLock === read("Cargo.lock")) throw new Error("Cargo.lock: no workspace crate versions were updated");
  write("Cargo.lock", cargoLock);
} else if (names.length === 0) {
  throw new Error(`no workspace crate has version ${current}`);
}

// npm + Tauri
const pkg = JSON.parse(read("app/package.json"));
pkg.version = next;
write("app/package.json", JSON.stringify(pkg, null, 2) + "\n");
const lock = JSON.parse(read("app/package-lock.json"));
lock.version = next;
if (lock.packages?.[""]) lock.packages[""].version = next;
write("app/package-lock.json", JSON.stringify(lock, null, 2) + "\n");
// Edit in place to keep the file's hand formatting.
const confText = read("app/src-tauri/tauri.conf.json");
const confNext = confText.replace(/^(  "version": ")[^"]+(")/m, `$1${next}$2`);
if (JSON.parse(confNext).version !== next) throw new Error("tauri.conf.json: version not updated");
write("app/src-tauri/tauri.conf.json", confNext);

// Changelog
const date = new Date().toISOString().slice(0, 10);
let section = changelog(next, date, commits);
let log;
try {
  log = read("CHANGELOG.md");
} catch {
  log = "# Changelog\n\nAll notable changes to Dictate. Generated from conventional commits by scripts/bump-version.mjs.\n\n";
}
// A section for this version written by hand (e.g. for the first release) is kept.
const existing = log.match(new RegExp(`^## ${next.replace(/\./g, "\\.")}( |$)[\\s\\S]*?(?=^## |(?![\\s\\S]))`, "m"));
if (existing) {
  section = existing[0];
} else {
  const marker = log.indexOf("\n## ");
  log = marker >= 0 ? `${log.slice(0, marker + 1)}${section}${log.slice(marker + 1)}` : `${log.trimEnd()}\n\n${section}`;
}
write("CHANGELOG.md", log);
if (notesOut) writeFileSync(notesOut, section);

console.log(`${current} -> ${next} (${effective}, ${commits.length} commit(s) since ${lastTag ?? "the beginning"})`);
if (process.env.GITHUB_OUTPUT && !dryRun) {
  appendFileSync(process.env.GITHUB_OUTPUT, `version=${next}\ntag=${tag}\nprerelease=${next.includes("-")}\n`);
}
