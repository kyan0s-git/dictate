#!/usr/bin/env node
// Release-time edits to app/src-tauri/tauri.conf.json (CI only; never committed).
//
// - Injects the updater public key from $TAURI_UPDATER_PUBKEY.
// - Without both the public key and $TAURI_SIGNING_PRIVATE_KEY, turns off
//   updater artifacts so the build still succeeds; such a build cannot
//   auto-update and the script says so loudly.

import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const path = join(import.meta.dirname, "..", "app", "src-tauri", "tauri.conf.json");
const conf = JSON.parse(readFileSync(path, "utf8"));
const pub = (process.env.TAURI_UPDATER_PUBKEY ?? "").trim();
const hasKey = (process.env.TAURI_SIGNING_PRIVATE_KEY ?? "").trim() !== "";

if (pub && hasKey) {
  conf.plugins.updater.pubkey = pub;
  conf.bundle.createUpdaterArtifacts = true;
  console.log("Updater: signing enabled, public key injected.");
} else {
  conf.bundle.createUpdaterArtifacts = false;
  const msg = "Updater signing is NOT configured (need vars.TAURI_UPDATER_PUBKEY and secrets.TAURI_SIGNING_PRIVATE_KEY); this build will not auto-update. See docs/RELEASING.md.";
  console.log(process.env.GITHUB_ACTIONS ? `::warning::${msg}` : msg);
}
writeFileSync(path, JSON.stringify(conf, null, 2) + "\n");
