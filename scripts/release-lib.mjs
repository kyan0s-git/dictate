// Pure helpers for the release workflow (tested in release-lib.test.mjs).

const SEMVER = /^(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z.-]+))?$/;

export function parse(v) {
  const m = SEMVER.exec(v.trim());
  if (!m) throw new Error(`not a semantic version: ${v}`);
  return { major: +m[1], minor: +m[2], patch: +m[3], pre: m[4] ?? null };
}

export function format({ major, minor, patch, pre }) {
  return `${major}.${minor}.${patch}${pre ? `-${pre}` : ""}`;
}

/**
 * Classify conventional-commit subjects/bodies into a bump level.
 * Pre-1.0, breaking changes bump the minor version (SemVer §4 convention).
 */
export function levelFromCommits(commits, current) {
  const v = parse(current);
  let level = "patch";
  for (const c of commits) {
    const breaking = /^[a-z]+(\([^)]*\))?!:/.test(c.subject) || /BREAKING[ -]CHANGE:/.test(c.body ?? "");
    if (breaking) return v.major === 0 ? "minor" : "major";
    if (/^feat(\([^)]*\))?:/.test(c.subject)) level = "minor";
  }
  return level;
}

/** Compute the next version. `level`: major | minor | patch | prerelease | release. */
export function bump(current, level, preid = "beta") {
  const v = parse(current);
  switch (level) {
    case "major":
      return format({ major: v.major + 1, minor: 0, patch: 0, pre: null });
    case "minor":
      return format({ major: v.major, minor: v.minor + 1, patch: 0, pre: null });
    case "patch":
      return v.pre ? format({ ...v, pre: null }) : format({ ...v, patch: v.patch + 1, pre: null });
    case "current":
      // First release: tag the version already in the files.
      return format(v);
    case "release":
      if (!v.pre) throw new Error(`${current} is not a prerelease`);
      return format({ ...v, pre: null });
    case "prerelease": {
      if (v.pre) {
        const parts = v.pre.split(".");
        const last = parts[parts.length - 1];
        if (parts[0] === preid && /^\d+$/.test(last)) {
          parts[parts.length - 1] = String(+last + 1);
          return format({ ...v, pre: parts.join(".") });
        }
        return format({ ...v, pre: `${preid}.0` });
      }
      return format({ ...v, patch: v.patch + 1, pre: `${preid}.0` });
    }
    default:
      throw new Error(`unknown bump level: ${level}`);
  }
}

const SECTIONS = [
  ["feat", "Features"],
  ["fix", "Bug fixes"],
  ["perf", "Performance"],
  ["security", "Security"],
  ["refactor", "Refactoring"],
  ["docs", "Documentation"],
];

/** Markdown changelog section for a release from conventional commits. */
export function changelog(version, date, commits) {
  const groups = new Map(SECTIONS.map(([k]) => [k, []]));
  const breaking = [];
  const other = [];
  for (const c of commits) {
    if (/^chore\(release\)/.test(c.subject)) continue;
    const m = /^([a-z]+)(?:\(([^)]*)\))?(!)?:\s*(.+)$/.exec(c.subject);
    const line = m ? `${m[2] ? `**${m[2]}:** ` : ""}${m[4]} (${c.hash.slice(0, 10)})` : `${c.subject} (${c.hash.slice(0, 10)})`;
    if (m?.[3] || /BREAKING[ -]CHANGE:/.test(c.body ?? "")) breaking.push(line);
    if (m && groups.has(m[1])) groups.get(m[1]).push(line);
    else if (!m || !["chore", "ci", "build", "test", "style"].includes(m[1])) other.push(line);
  }
  let out = `## ${version} — ${date}\n\n`;
  if (breaking.length) out += `### ⚠ Breaking changes\n\n${breaking.map((l) => `- ${l}`).join("\n")}\n\n`;
  for (const [k, title] of SECTIONS) {
    const items = groups.get(k);
    if (items.length) out += `### ${title}\n\n${items.map((l) => `- ${l}`).join("\n")}\n\n`;
  }
  if (other.length) out += `### Other changes\n\n${other.map((l) => `- ${l}`).join("\n")}\n\n`;
  if (!commits.length) out += "_No changes since the previous release._\n\n";
  return out;
}

/** Replace `version = "…"` inside the `[workspace.package]` table only. */
export function setCargoWorkspaceVersion(toml, version) {
  const re = /(\[workspace\.package\][^[]*?\nversion\s*=\s*")([^"]+)(")/;
  if (!re.test(toml)) throw new Error("[workspace.package] version not found in Cargo.toml");
  return toml.replace(re, `$1${version}$3`);
}

export function getCargoWorkspaceVersion(toml) {
  const m = /\[workspace\.package\][^[]*?\nversion\s*=\s*"([^"]+)"/.exec(toml);
  if (!m) throw new Error("[workspace.package] version not found in Cargo.toml");
  return m[1];
}

/** Update the versions of workspace (path) packages in Cargo.lock. */
export function setCargoLockVersions(lock, names, version) {
  let out = lock;
  for (const name of names) {
    const re = new RegExp(`(\\[\\[package\\]\\]\\nname = "${name.replace(/[-]/g, "\\-")}"\\nversion = ")([^"]+)(")`, "g");
    out = out.replace(re, `$1${version}$3`);
  }
  return out;
}
