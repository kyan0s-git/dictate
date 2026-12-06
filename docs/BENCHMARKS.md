# Benchmarks

Status: **the tooling exists; no calibrated numbers yet.** Spec §13 lists the targets (final-pass WER ≤ 8 % on clean English, DER, real-time factors and RAM per tier). None of them has been measured on reference hardware.

## Tools

`dictate-bench` (crate `crates/dictate-bench`):

```bash
cargo run -p dictate-bench -- probe
```

```bash
cargo run -p dictate-bench -- wer reference.txt hypothesis.txt
```

```bash
cargo run -p dictate-bench -- der reference.json hypothesis.json
```

- `wer` normalises case and punctuation, then reports WER with substitution, deletion and insertion counts.
- `der` takes speaker-turn lists (`[{ "start_ms": 0, "end_ms": 1000, "speaker": 0, "confidence": 1.0 }, ...]`) and scores them with optimal speaker mapping and 10 ms frames, with no collar. Overlapped speech counts once per speaker.
- `probe` is the first-run hardware probe that picks tier A, B or C.

## Hardware probe: not calibrated

The probe reads core count and RAM and times a short matrix-multiply workload sized like one second of a ~100M-parameter encoder. It does not detect GPUs yet (the app passes `has_gpu = false`). The current rule (`HardwareProfile::tier` in `dictate-core`) is: C needs 32 GB RAM, 12+ logical cores and a score under 0.08; B needs 15 GB, 6+ cores and the same score; everything else is A. These thresholds are **placeholders**. On a cloud VM the workload measured about 0.005, which says little about laptops. Until it is calibrated, users can override the tier in Settings → Models, and the override is saved in the library.

To calibrate, run `probe` together with an end-to-end final pass of a fixed 10-minute recording on each reference machine listed in §13 (Tier A x86, Tier A ARM/M1, Tier B Windows laptop). Set the thresholds so that each tier meets the §12.3 budgets, then record the results here.

## Measured so far (functional checks only)

These checks ran on a 4-vCPU Linux cloud VM with no GPU, using models installed through the app's model manager. They confirm that the pipeline works; they are not benchmarks.

- Importing a short English WAV, finalising it with Moonshine base, pyannote segmentation and WeSpeaker, then generating notes with Qwen3-1.7B in the LLM host all completed, and the notes carried transcript citations.
- One observation: with a single speaker, the speaker label came out as "Speaker 2" instead of "Speaker 1". This is cosmetic.

## To do

- A WER/DER corpus with licences that allow redistribution (for example LibriSpeech test-clean and AMI headset mix) and a script that runs the worker over it.
- The Opus 16 vs 24 kbps WER delta (spec §6).
- A CI job that runs the suite on release candidates and fails on a regression of more than 10 % (spec §13).
