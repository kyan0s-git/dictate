#!/usr/bin/env node
// Build the sidecar binaries Tauri bundles via `externalBin`
// (app/src-tauri/tauri.release.conf.json) and copy them to
// app/src-tauri/binaries/<name>-<target-triple>[.exe].
//
//   node scripts/build-sidecars.mjs [--target <triple>] [--profile release|dev]
//
// Each sidecar is built in its OWN cargo invocation. Building
// dictate-llm-host (feature `llama`) together with the worker or the app
// would unify dictate-llm's features and link llama.cpp next to ONNX
// Runtime, which corrupts the heap (see docs/adr/0001-llm-sidecar.md).

import { execFileSync } from "node:child_process";
import { copyFileSync, chmodSync, mkdirSync } from "node:fs";
import { join } from "node:path";

const root = join(import.meta.dirname, "..");
const args = process.argv.slice(2);
const opt = (name, dflt) => {
  const i = args.indexOf(`--${name}`);
  return i >= 0 ? args[i + 1] : dflt;
};
const host = execFileSync("rustc", ["-vV"], { encoding: "utf8" }).match(/^host: (\S+)$/m)?.[1];
const target = opt("target", host);
const profile = opt("profile", "release");
const exe = target.includes("windows") ? ".exe" : "";

const SIDECARS = [
  { pkg: "dictate-worker", features: "sherpa" },
  // Apple Silicon: llama.cpp with Metal, so the notes LLM runs on the GPU.
  { pkg: "dictate-llm-host", features: target === "aarch64-apple-darwin" ? "llama,metal" : "llama" },
];

const outDir = join(root, "app", "src-tauri", "binaries");
mkdirSync(outDir, { recursive: true });

for (const { pkg, features } of SIDECARS) {
  const cargoArgs = ["build", "-p", pkg, "--features", features, "--target", target, "--locked"];
  if (profile === "release") cargoArgs.push("--release");
  console.log(`> cargo ${cargoArgs.join(" ")}`);
  execFileSync("cargo", cargoArgs, { cwd: root, stdio: "inherit" });
  const built = join(root, "target", target, profile === "release" ? "release" : "debug", `${pkg}${exe}`);
  const dest = join(outDir, `${pkg}-${target}${exe}`);
  copyFileSync(built, dest);
  if (!exe) chmodSync(dest, 0o755);
  console.log(`  -> ${dest}`);
}
