#!/usr/bin/env node
// Build the sidecar binaries Tauri bundles via `externalBin`
// (app/src-tauri/tauri.release.conf.json) and copy them to
// app/src-tauri/binaries/<name>-<target-triple>[.exe].
//
//   node scripts/build-sidecars.mjs [--target <triple>] [--profile release|dev]
//
// On Apple Silicon (aarch64-apple-darwin) it also builds the Swift helper
// sidecars/dictate-ane (Neural Engine transcription; needs Xcode's Swift
// toolchain) and adds it to `externalBin` in tauri.release.conf.json for
// that build only.
//
// Each sidecar is built in its OWN cargo invocation. Building
// dictate-llm-host (feature `llama`) together with the worker or the app
// would unify dictate-llm's features and link llama.cpp next to ONNX
// Runtime, which corrupts the heap (see docs/adr/0001-llm-sidecar.md).

import { execFileSync } from "node:child_process";
import { copyFileSync, chmodSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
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

// ---- Neural Engine helper (Swift), Apple Silicon only ----------------------
if (target === "aarch64-apple-darwin") {
  const pkgDir = join(root, "sidecars", "dictate-ane");
  const config = profile === "release" ? "release" : "debug";
  const swiftArgs = ["build", "-c", config, "--package-path", pkgDir, "--arch", "arm64"];
  console.log(`> swift ${swiftArgs.join(" ")}`);
  execFileSync("swift", swiftArgs, { cwd: root, stdio: "inherit" });
  const binPath = execFileSync("swift", [...swiftArgs, "--show-bin-path"], { cwd: root, encoding: "utf8" }).trim();
  const built = join(binPath, "dictate-ane");
  const dest = join(outDir, `dictate-ane-${target}`);
  copyFileSync(built, dest);
  chmodSync(dest, 0o755);
  console.log(`  -> ${dest}`);
  // Next to the worker in cargo's target dirs too, for `tauri dev` and the
  // eval harness (the worker looks for the helper beside itself).
  for (const dir of [join(root, "target", target, config), join(root, "target", config)]) {
    mkdirSync(dir, { recursive: true });
    copyFileSync(built, join(dir, "dictate-ane"));
    chmodSync(join(dir, "dictate-ane"), 0o755);
  }
  const confPath = join(root, "app", "src-tauri", "tauri.release.conf.json");
  const conf = JSON.parse(readFileSync(confPath, "utf8"));
  const bins = conf.bundle.externalBin;
  if (!bins.includes("binaries/dictate-ane")) {
    bins.push("binaries/dictate-ane");
    writeFileSync(confPath, JSON.stringify(conf, null, 2) + "\n");
    console.log("  externalBin += binaries/dictate-ane (this build only; do not commit)");
  }
}
