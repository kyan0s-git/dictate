#!/usr/bin/env bash
# Checks the Neural Engine transcriber against the CPU (ONNX) path on an
# Apple Silicon Mac, for accuracy and power, and writes one JSON report.
#
#   scripts/mac-check.sh [--sets DIR] [--models DIR] [--cases a,b] [--no-power]
#
# 1. Builds the sidecars (worker, LLM host, Neural Engine helper) and the
#    eval harness, and runs the helper's own tests.
# 2. Runs the eval set twice on the same cases: transcription on the
#    Neural Engine, then on the CPU (DICTATE_ASR_ENGINE=cpu).
# 3. Unless --no-power: samples whole-chip power (CPU, GPU, Neural Engine)
#    with `sudo powermetrics` during each run. That needs your password once.
# 4. Writes mac-check-report.json: per case WER, time, CPU time and the
#    engine used for both runs, average power per run, and the ship gate
#    (Neural Engine WER within 0.3 points of the CPU path on every case,
#    with less CPU time).
#
# Models: by default the app's own models folder. The Core ML model is
# installed there if missing (about 480 MB, checked against pinned hashes).
# Eval sets: built as in crates/dictate-bench/eval/README.md (same seeds as
# docs/BENCHMARKS.md); pass --sets if you already have them.

set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
sets="$root/eval/sets"
models="$HOME/Library/Application Support/dev.dictate.app/models"
cases="lecture-clean-1,lecture-clean-2,lecture-other-1,meeting-2spk,meeting-3spk"
power=1
while [ $# -gt 0 ]; do
  case "$1" in
    --sets) sets="$2"; shift 2 ;;
    --models) models="$2"; shift 2 ;;
    --cases) cases="$2"; shift 2 ;;
    --no-power) power=0; shift ;;
    *) echo "unknown argument $1" >&2; exit 2 ;;
  esac
done

if [ "$(uname -s)" != "Darwin" ] || [ "$(uname -m)" != "arm64" ]; then
  echo "This check needs an Apple Silicon Mac." >&2
  exit 1
fi
if [ ! -f "$sets/manifest.json" ]; then
  echo "No eval sets in $sets. Build them first (crates/dictate-bench/eval/README.md, step 1)," >&2
  echo "or pass --sets DIR." >&2
  exit 1
fi
if [ ! -d "$models" ]; then
  echo "No models folder at $models. Run Dictate once and install the recommended models, or pass --models DIR." >&2
  exit 1
fi

out="$root/mac-check"
mkdir -p "$out"
target=aarch64-apple-darwin

echo "== Building (sidecars, Neural Engine helper, eval harness)"
(cd "$root" && node scripts/build-sidecars.mjs --target "$target")
(cd "$root" && cargo build --release --locked -p dictate-service --example eval --target "$target")
# Restore the release config build-sidecars edits for bundling.
(cd "$root" && git checkout -- app/src-tauri/tauri.release.conf.json 2>/dev/null || true)

echo "== Helper tests"
helper_tests="passed"
if ! swift test --package-path "$root/sidecars/dictate-ane" >"$out/swift-test.log" 2>&1; then
  helper_tests="failed (see mac-check/swift-test.log; XCTest needs the full Xcode, not only the Command Line Tools)"
fi
echo "   $helper_tests"

eval_bin="$root/target/$target/release/examples/eval"
# The app's efficient profile: one thread per performance core.
threads="$(sysctl -n hw.perflevel0.logicalcpu 2>/dev/null || echo 8)"
worker_dir="$root/target/$target/release"
install_arg=()
if [ ! -f "$models/parakeet-tdt-0.6b-v3-coreml/model.json" ]; then
  install_arg=(--install parakeet-tdt-0.6b-v3-coreml)
fi

run_eval() { # name, extra env
  local name="$1"; shift
  local pm_pid=""
  if [ "$power" = 1 ]; then
    sudo powermetrics --samplers cpu_power,gpu_power,ane_power -i 1000 >"$out/power-$name.txt" 2>/dev/null &
    pm_pid=$!
  fi
  echo "== Eval: $name"
  env "$@" "$eval_bin" --worker "$worker_dir" --models "$models" --sets "$sets" \
    --tier B --threads "$threads" --cases "$cases" --out "$out/eval-$name.json" ${install_arg[@]+"${install_arg[@]}"}
  install_arg=()
  if [ -n "$pm_pid" ]; then
    sudo kill "$pm_pid" 2>/dev/null || true
    wait "$pm_pid" 2>/dev/null || true
  fi
}

if [ "$power" = 1 ]; then
  echo "powermetrics needs administrator rights:"
  sudo -v
fi
run_eval neural_engine DICTATE_ASR_ENGINE=auto
run_eval cpu DICTATE_ASR_ENGINE=cpu

echo "== Report"
python3 -I - "$out" "$helper_tests" <<'PY'
import json, re, sys, pathlib
out = pathlib.Path(sys.argv[1]); helper_tests = sys.argv[2]

def load(name):
    d = json.loads((out / f"eval-{name}.json").read_text())
    return {c["case"]: c for c in d["results"]}

def watts(name):
    p = out / f"power-{name}.txt"
    if not p.exists():
        return None
    t = p.read_text()
    avg = lambda key: (lambda v: round(sum(v) / len(v) / 1000, 2) if v else None)(
        [int(x) for x in re.findall(rf"{key} Power: (\d+) mW", t)])
    return {"cpu_w": avg("CPU"), "gpu_w": avg("GPU"), "ane_w": avg("ANE"), "combined_w": avg("Combined")}

ne, cpu = load("neural_engine"), load("cpu")
cases, gate = [], True
for name in sorted(set(ne) & set(cpu)):
    a, b = ne[name], cpu[name]
    ea, eb = a.get("energy") or {}, b.get("energy") or {}
    ca = sum(s["cpu_ms"] for s in ea.get("stages", []))
    cb = sum(s["cpu_ms"] for s in eb.get("stages", []))
    wa, wb = a.get("wer"), b.get("wer")
    ok = (wa is not None and wb is not None and wa - wb <= 0.003 and ca < cb
          and ea.get("asr_hardware") == "neural_engine")
    gate &= ok
    cases.append({
        "case": name, "audio_s": a.get("audio_seconds"),
        "neural_engine": {"wer": wa, "seconds": a.get("finalize_seconds"), "cpu_ms": ca,
                          "engine": ea.get("asr_hardware"), "note": ea.get("asr_note"),
                          "asr_stage": next((s for s in ea.get("stages", []) if s["stage"] == "asr"), None)},
        "cpu": {"wer": wb, "seconds": b.get("finalize_seconds"), "cpu_ms": cb,
                "engine": eb.get("asr_hardware"),
                "asr_stage": next((s for s in eb.get("stages", []) if s["stage"] == "asr"), None)},
        "passes": ok,
    })
report = {
    "helper_tests": helper_tests,
    "power": {"neural_engine": watts("neural_engine"), "cpu": watts("cpu")},
    "cases": cases,
    "ship_gate": "pass" if gate and cases else "fail",
}
(out / "mac-check-report.json").write_text(json.dumps(report, indent=2) + "\n")
for c in cases:
    n, p = c["neural_engine"], c["cpu"]
    print(f'{c["case"]:22} WER {n["wer"]} vs {p["wer"]}   CPU {n["cpu_ms"]/1000:.0f}s vs {p["cpu_ms"]/1000:.0f}s   '
          f'{n["seconds"]}s vs {p["seconds"]}s   {"ok" if c["passes"] else "CHECK"}')
print("power (W):", report["power"])
print("ship gate:", report["ship_gate"])
print(f"report: {out / 'mac-check-report.json'}")
PY
