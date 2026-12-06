# Benchmarks

Status: **an end-to-end accuracy eval exists and has been run on one cloud VM (results below); nothing has been measured on reference laptops yet.** Spec §13 lists the targets (final-pass WER ≤ 8 % on clean English, DER, real-time factors and RAM per tier).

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

## End-to-end eval (LibriSpeech, 13 cases)

How to build the sets and run the eval: [`crates/dictate-bench/eval/README.md`](../crates/dictate-bench/eval/README.md). Each case is imported through `Service::import_file` and finalised by the real worker (ASR, diarization, alignment, Qwen3-1.7B notes and Opus transcode), exactly as the app does it. The audio is LibriSpeech test-clean and test-other (CC-BY-4.0) with a fixed seed. The "meetings" are **synthetic**: utterances from different speakers are concatenated, with optional overlap or 10 dB babble noise. They are not real conversations, so DER here is optimistic about real meetings in some ways and pessimistic in others.

Setup: a 4-vCPU Linux cloud VM with no GPU, release build, default thread count. WER and DER are in %. DER uses no collar and is scored on the final transcript's speaker turns. "Diarizer-only DER" scores the diarizer's raw turns before alignment. RTF is wall-clock finalisation time divided by audio length, including LLM notes. **v1** is the first pipeline. **Final** is the pipeline after the fixes the eval led to (see below).

### Tier A (Moonshine base int8)

| Case | WER v1 | WER final | DER v1 | DER final | diarizer-only DER | speakers (ref/found) | RTF |
|---|---|---|---|---|---|---|---|
| lecture-clean-1 | 4.3 | 4.0 | — | — | — | 1/1 | 0.404 |
| lecture-clean-2 | 0.9 | 0.9 | — | — | — | 1/1 | 0.386 |
| lecture-clean-3 | 3.5 | 3.5 | — | — | — | 1/1 | 0.366 |
| lecture-other-1 | 5.5 | 5.5 | — | — | — | 1/1 | 0.462 |
| lecture-other-2 | 4.8 | 4.8 | — | — | — | 1/1 | 0.319 |
| meeting-2spk | 2.3 | 2.3 | 15.5 | 18.1 | 22.0 | 2/2 | 0.402 |
| meeting-3spk | 5.0 | 5.0 | 8.8 | 10.8 | 14.5 | 3/3 | 0.446 |
| meeting-4spk | 5.2 | 5.2 | 13.0 | 15.1 | 17.3 | 4/5 | 0.45 |
| meeting-2spk-other | 5.9 | 6.9 | 5.3 | 7.0 | 13.3 | 2/2 | 0.342 |
| meeting-2spk-overlap | 3.4 | 3.4 | 6.8 | 8.2 | 9.6 | 2/2 | 0.289 |
| meeting-3spk-babble10db | 10.8 | 12.8 | 40.4 | 41.9 | 51.8 | 3/3 | 0.391 |
| format-flac-48k-stereo | 4.5 | 4.8 | 3.5 | 5.7 | 8.2 | 2/2 | 0.38 |
| format-mp3-44k-stereo | 4.8 | 4.8 | 3.5 | 6.0 | 9.4 | 2/2 | 0.38 |

### Tier B (Parakeet TDT 0.6B v3 int8)

| Case | WER v1 | WER final | DER v1 | DER final | diarizer-only DER | speakers (ref/found) | RTF |
|---|---|---|---|---|---|---|---|
| lecture-clean-1 | 2.8 | 2.8 | — | — | — | 1/1 | 0.439 |
| lecture-clean-2 | 0.9 | 0.9 | — | — | — | 1/1 | 0.445 |
| lecture-clean-3 | 3.5 | 3.5 | — | — | — | 1/1 | 0.412 |
| lecture-other-1 | 3.6 | 3.6 | — | — | — | 1/1 | 0.562 |
| lecture-other-2 | 1.5 | 1.5 | — | — | — | 1/1 | 0.397 |
| meeting-2spk | 1.8 | 1.8 | 15.2 | 15.0 | 22.0 | 2/2 | 0.424 |
| meeting-3spk | 3.9 | 3.9 | 9.5 | 9.5 | 14.5 | 3/3 | 0.487 |
| meeting-4spk | 3.4 | 3.4 | 14.1 | 14.1 | 17.3 | 4/5 | 0.603 |
| meeting-2spk-other | 29.0 | 3.8 | 25.2 | 4.9 | 13.3 | 2/2 | 0.448 |
| meeting-2spk-overlap | 3.7 | 3.2 | 7.3 | 7.4 | 9.6 | 2/2 | 0.541 |
| meeting-3spk-babble10db | 55.0 | 52.4 | 66.1 | 62.3 | 51.8 | 3/3 | 0.483 |
| format-flac-48k-stereo | 1.3 | 1.3 | 4.4 | 4.4 | 8.2 | 2/2 | 0.565 |
| format-mp3-44k-stereo | 0.6 | 0.6 | 4.5 | 4.5 | 9.4 | 2/2 | 0.525 |

### What the eval found and changed

- **Parakeet dropped whole utterances when one chunk held two speakers** (meeting-2spk-other: 29 % WER, almost all deletions). Diarization now runs before ASR. For engines that prefer single-speaker chunks (Parakeet / NeMo transducer), speaker changes become chunk barriers, snapped to a VAD pause within ±1 s. A change with no nearby pause is dropped, because cutting mid-speech hurt the overlap case (13 %) in an experiment. Result: 29 % → 3.8 %.
- **Moonshine has no word timestamps**, so its evenly spread word times now get remapped onto the VAD speech inside each chunk. This keeps words out of pauses.
- **A repeated 7-24 word phrase** (decoder looping, seen in babble) is now collapsed per chunk and over the stitched transcript, next to the existing 1-6-gram loop guard.
- A wrong hypothesis was ruled out on the way. The diarizer-only DER shows that Moonshine's speaker confusion comes from the diarizer, not from the word timing.

### Known weaknesses (not fixed)

- **Babble noise at 10 dB**: Parakeet degrades badly (52 % WER). Speech with no pauses gives the barriers nothing to snap to. Moonshine holds up better (12.8 %, v1 10.8 %).
- **Diarization**: the 4-speaker case finds 5 speakers. Diarizer-only DER is 13-22 % on clean synthetic meetings and 52 % under babble. Confusion is the main term.
- **Tier A DER rose about 2 points from v1 to final, all of it in "missed" time.** Confusion is unchanged (e.g. meeting-2spk 15.0 s vs 14.9 s). Words now sit only on detected speech, while the reference turns span whole utterances, including their leading and trailing silence. This is a scoring artifact, not a regression, but it should be fixed by trimming the reference to VAD speech before the numbers are treated as absolute.
- RTF of 0.3-0.6 includes about 20 s of LLM notes per case. These figures come from a cloud VM, not the reference laptops in §13.

## To do

- Real multi-party recordings with reference turns (AMI headset mix, CC-BY-4.0), to replace the synthetic meetings.
- Trim reference turns to VAD speech so that DER "missed" stops counting edge silence.
- The Opus 16 vs 24 kbps WER delta (spec §6).
- A CI job that runs a short subset on release candidates and fails on a regression of more than 10 % (spec §13). It needs cached models in CI.
- Hardware-probe calibration on the §13 reference machines (above).
