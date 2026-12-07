# Benchmarks

Status: an end-to-end eval runs the real product path over LibriSpeech-built meetings and three real AMI meetings. It has been run on one cloud VM (results below). The hardware tiers are calibrated from that VM and then correct themselves from each machine's own measured speed. **Nothing has been measured on the reference laptops in spec §13 yet.**

## Tools

`dictate-bench` (crate `crates/dictate-bench`):

```bash
cargo run --release -p dictate-bench -- probe
```

```bash
cargo run -p dictate-bench -- wer reference.txt hypothesis.txt
```

```bash
cargo run -p dictate-bench -- der reference.json hypothesis.json
```

- `wer` ignores case, punctuation and filler words (*uh, um, hmm, mm, mhm, ah, er, erm, eh*), then reports WER with substitution, deletion and insertion counts.
- `der` takes speaker-turn lists (`[{ "start_ms": 0, "end_ms": 1000, "speaker": 0, "confidence": 1.0 }, ...]`) and scores them with optimal speaker mapping on 10 ms frames, with no collar. Overlapped speech counts once per speaker.
- `probe` prints the hardware profile and the tier it selects.

## Hardware tiers

A tier is chosen if its default speech models are predicted to finish the final pass (diarization + ASR) within the spec §12.3 budget: **real-time factor 0.17** (10 minutes for a 60-minute recording). The tier also needs enough RAM: B 12 GB, C 24 GB. C also needs a GPU for the notes LLM (Metal on Apple Silicon) or at least 12 cores. The highest tier that passes wins (`HardwareProfile::tier` in `dictate-core`).

The predicted final-pass RTF comes from these sources, best first:

1. **The machine's own measurement.** After every recording or import of 60 s or more, the worker times the final pass and stores a moving average (70 % old, 30 % new) per tier in the library's settings (`perf.final_rtf.<tier>`). A machine that turns out slower than predicted drops a tier; a faster one moves up.
2. **Another tier's measurement on this machine,** scaled by the reference ratio between the tiers.
3. **The probe,** used until real jobs have run: reference RTF × (this machine's probe ÷ reference probe).

The probe runs a naive matrix multiply on every core at once (whole-machine throughput, because ASR and diarization use all cores). It takes the best of five 0.3 s rounds and takes about 1.5 s in total. Reference values, from the eval below on a 4-vCPU x86-64 cloud VM with 16 GB RAM and no GPU:

| | Tier A (Moonshine base) | Tier B / C (Parakeet TDT 0.6B v3) |
|---|---|---|
| final-pass RTF, 13 LibriSpeech cases (2,024 s) | 0.164 | 0.199 |
| final-pass RTF, 3 AMI meetings (1,800 s) | 0.140 | 0.162 |

The reference probe value is 0.000182: the median of 15 idle runs, with a spread of ±20 % between runs on that VM. So that VM is tier A: B would take 0.199, over budget. A machine with 1.5× its throughput and 12 GB of RAM is tier B. Users can still override the tier in Settings → Models.

**Not yet done:** running the probe and a timed final pass on the §13 reference laptops (x86 tier A, Apple M1, Windows tier B). The self-measurement in step 1 is meant to correct the probe's error on those machines, but that has not been observed on real hardware.

## End-to-end eval

How to build the sets and run the eval: [`crates/dictate-bench/eval/README.md`](../crates/dictate-bench/eval/README.md). Each case is imported through `Service::import_file` and finalised by the real worker sidecar (VAD, diarization, ASR, alignment, Qwen3-1.7B notes, Opus transcode), exactly as in the app.

The sets:

- **LibriSpeech (13 cases):** test-clean and test-other utterances concatenated into lectures and 2–4-speaker "meetings", with optional overlap or 10 dB four-voice babble. Reference turns are trimmed to speech.
- **AMI (3 cases):** the first 10 minutes of ES2004a, IS1009a and TS3003a (headset mix, four participants each, real crosstalk). Reference turns are BUT's "only_words" RTTMs. In the first 10 minutes of TS3003a the presenter speaks 490 s and the other three 18 s together.

Setup: release build, 4 threads, the 4-vCPU VM above. WER and DER are in %. "DER now" uses no collar and scores the final transcript's speaker turns. "Diarizer-only DER" scores the diarizer's own turns. RTF includes LLM notes (about 20 s per case).

"Before" means the pipeline as of the previous benchmark: sherpa-onnx's own clustering with WeSpeaker ResNet34. For tier B meetings, "before" also includes hard chunk barriers. Those earlier runs scored DER against untrimmed reference turns, so their DER is not comparable and is left out. **Speaker confusion time** does not depend on the trimming and is compared instead.

### Tier A

| Case | WER before | WER now | DER now | DER now, 250 ms collar | diarizer-only DER | confusion before → now (s) | speakers ref / found before → now | RTF |
|---|---|---|---|---|---|---|---|---|
| lecture-clean-1 | 4.0 | 4.0 | — | — | — | — | 1 / 1 → 1 | 0.46 |
| lecture-clean-2 | 0.9 | 0.9 | — | — | — | — | 1 / 1 → 1 | 0.38 |
| lecture-clean-3 | 3.5 | 3.5 | — | — | — | — | 1 / 1 → 1 | 0.35 |
| lecture-other-1 | 5.5 | 5.5 | — | — | — | — | 1 / 1 → 1 | 0.43 |
| lecture-other-2 | 4.8 | 4.8 | — | — | — | — | 1 / 1 → 1 | 0.30 |
| meeting-2spk | 2.3 | 2.3 | 8.8 | 4.9 | 10.7 | 14.8 → 0.0 | 2 / 2 → 2 | 0.34 |
| meeting-3spk | 5.0 | 5.0 | 9.0 | 3.7 | 7.1 | 3.9 → 0.0 | 3 / 3 → 3 | 0.42 |
| meeting-4spk | 5.2 | 5.2 | 7.1 | 2.7 | 5.7 | 13.6 → 0.0 | 4 / 5 → 4 | 0.38 |
| meeting-2spk-other | 6.9 | 6.9 | 8.0 | 4.2 | 8.5 | 0.2 → 0.0 | 2 / 2 → 2 | 0.34 |
| meeting-2spk-overlap | 3.4 | 3.4 | 9.0 | 2.7 | 4.8 | 0.7 → 0.9 | 2 / 2 → 2 | 0.47 |
| meeting-3spk-babble10db | 12.8 | 12.8 | 28.1 | 19.0 | 26.7 | 37.7 → 4.3 | 3 / 3 → 3 | 0.41 |
| format-flac-48k-stereo | 4.8 | 4.8 | 2.8 | 0.7 | 2.8 | 0.0 → 0.0 | 2 / 2 → 2 | 0.40 |
| format-mp3-44k-stereo | 4.8 | 4.8 | 2.7 | 0.8 | 4.0 | 0.0 → 0.0 | 2 / 2 → 2 | 0.39 |
| ami-ES2004a | — | 37.0 | 36.4 | 26.3 | 25.0 | — → 11.0 | 4 / 4 | 0.38 |
| ami-IS1009a | — | 27.7 | 31.3 | 20.6 | 24.5 | — → 29.6 | 4 / 4 | 0.36 |
| ami-TS3003a | — | 19.4 | 14.3 | 9.4 | 11.8 | — → 4.6 | 4 / 1 | 0.24 |

### Tier B

For the babble and AMI rows, "WER before" is the previous run of this table, without the sparse-chunk retry and the Moonshine fallback described below. The other tier B rows did not change. Tier B now matches or beats tier A on every case.

| Case | WER before | WER now | DER now | DER now, 250 ms collar | diarizer-only DER | confusion before → now (s) | speakers ref / found before → now | RTF |
|---|---|---|---|---|---|---|---|---|
| lecture-clean-1 | 2.8 | 2.8 | — | — | — | — | 1 / 1 → 1 | 0.48 |
| lecture-clean-2 | 0.9 | 0.9 | — | — | — | — | 1 / 1 → 1 | 0.47 |
| lecture-clean-3 | 3.5 | 3.5 | — | — | — | — | 1 / 1 → 1 | 0.41 |
| lecture-other-1 | 3.6 | 3.6 | — | — | — | — | 1 / 1 → 1 | 0.52 |
| lecture-other-2 | 1.5 | 1.5 | — | — | — | — | 1 / 1 → 1 | 0.36 |
| meeting-2spk | 1.8 | 1.8 | 7.7 | 3.0 | 10.7 | 14.2 → 0.0 | 2 / 2 → 2 | 0.39 |
| meeting-3spk | 3.9 | 3.5 | 7.7 | 2.4 | 7.1 | 3.6 → 0.0 | 3 / 3 → 3 | 0.45 |
| meeting-4spk | 3.4 | 3.4 | 8.1 | 2.7 | 5.7 | 14.0 → 0.0 | 4 / 5 → 4 | 0.41 |
| meeting-2spk-other | 3.8 | 3.8 | 9.9 | 4.9 | 8.5 | 0.0 → 0.0 | 2 / 2 → 2 | 0.39 |
| meeting-2spk-overlap | 3.2 | 3.4 | 8.9 | 2.5 | 4.8 | 0.5 → 1.0 | 2 / 2 → 2 | 0.41 |
| meeting-3spk-babble10db | 39.3 | 10.0 | 28.4 | 18.9 | 26.7 | 25.3 → 4.6 | 3 / 3 → 3 | 0.55 |
| format-flac-48k-stereo | 1.3 | 1.3 | 5.4 | 2.3 | 2.8 | 0.0 → 0.0 | 2 / 2 → 2 | 0.50 |
| format-mp3-44k-stereo | 0.6 | 0.6 | 5.7 | 2.5 | 4.0 | 0.0 → 0.0 | 2 / 2 → 2 | 0.45 |
| ami-ES2004a | 29.7 | 27.0 | 34.6 | 25.3 | 25.0 | — → 8.6 | 4 / 4 | 0.26 |
| ami-IS1009a | 35.9 | 25.1 | 30.4 | 20.1 | 24.5 | — → 24.8 | 4 / 4 | 0.32 |
| ami-TS3003a | 22.0 | 17.7 | 16.7 | 12.1 | 11.8 | — → 4.6 | 4 / 1 | 0.39 |

**v0.2 (weak-audio levelling, lecture roles).** Rerun of the whole table: every case is unchanged except those whose level the new step raises (ES2004a +13.9 dB, TS3003a +19.8 dB, the two format cases +4.0 / +6.5 dB):

| Case | WER v0.1 → v0.2 | DER v0.1 → v0.2 |
|---|---|---|
| ami-ES2004a | 27.0 → 25.5 | 34.6 → 34.4 |
| ami-TS3003a | 17.7 → 17.8 | 16.7 → 14.8 |
| format-flac-48k-stereo | 1.3 → 1.9 (2 words of 311) | 5.4 → 5.3 |
| format-mp3-44k-stereo | 0.6 → 1.9 (4 words of 311) | 5.7 → 5.5 |

### Classrooms: weak audio, teacher vs classmates (tier B)

`crates/dictate-bench/eval/make_classroom.py` builds four synthetic cases from LibriSpeech speakers the other cases do not use, meant to look like a laptop recording a class:

- **The teacher** is far from the microphone: convolved with a synthetic room response (RT60 0.7 s, direct-to-reverberant ratio −4 dB), at about −30 dBFS.
- **Two classmates** sit next to the laptop: dry speech at about −22 dBFS. They make eight remarks under 5 s each, half over the teacher and half in pauses.
- There is low-passed room noise at −55 dBFS.
- `lecture-far` is the teacher alone.
- The `-weak` variants are the same recordings 22 dB quieter, plus microphone self-noise at −72 dBFS (about −50 dBFS speech).

The lecture template is used. Metrics:
- **WER** scores everything said (teacher and classmates).
- **Teacher WER** scores the words labelled as the teacher's against the teacher's reference.
- **Teacher time** is the share of the teacher's speech labelled as the teacher.
- **Classmates rejected** is the share of classmates' speech (where the teacher is silent) not labelled as the teacher.

| Case | WER before → now | DER before → now | teacher WER before (all words) → now (teacher's words) | teacher time | classmates rejected |
|---|---|---|---|---|---|
| classroom-near | 27.1 → 22.7 | 19.9 → 18.5 | 27.5 → 14.6 | 94.1 % | 71.4 % |
| classroom-near-weak | 25.6 → 26.4 | 16.2 → 19.1 | 23.9 → 19.6 | 90.9 % | 71.4 % |
| lecture-far | 6.9 → 5.8 | 14.5 → 12.3 | 6.9 → 5.8 | 99.4 % | — |
| lecture-far-weak | 18.6 → 8.0 | 52.4 → 10.7 | 18.6 → 8.0 | 97.8 % | — |

- **Levelling** (`dsp::speech_gain`) does most of the work for the lone far teacher. 22 dB too quiet, WER was 18.6 % against 6.9 % at a normal level. Levelling brought it to 8.0 %, with the normal-level copy at 5.8 %. A +2 dB nudge to an already-healthy recording changed the babble case from 10.0 to 16.4 % in a trial run. Recordings less than 3 dB short of −20 dBFS are therefore left alone.
- **A split teacher.** At −50 dBFS, the diarizer split the teacher into two clusters at the same level, both talking in long turns (7.5 and 6.8 s): DER was 45 %. A cluster within 3 dB of the teacher's level whose turns (merged across gaps under 1.5 s) average at least 5 s is merged back, which brought DER to 10.7 %.
- **Classmates.** The diarizer finds one of the two classmates, at 6–7 dB above the teacher, in 2.8 s turns. The other classmate's remarks fell inside the teacher's cluster: 29 % of classmate time was not rejected. Leaving classmates out of the teacher's words takes teacher WER from 17.6 to 14.6 % (22.3 to 19.6 % weak).
- **Classmates inside teacher turns** (`roles::find_classmates`). Each teacher turn is scanned in 1.5 s windows (0.5 s hop, plus one aligned to the turn's end). A window is a candidate if it is at least 4 dB above the teacher's median level and its CAM++ embedding is at least 0.5 (cosine) from the teacher's voice, or nearer a known classmate. A run of candidates is accepted if its mean distance is at least 0.6 and its mean level at least 5 dB over the teacher, or it is nearer a classmate than the teacher. It joins a classmate within 0.6 or becomes a new one. Tuned on six dev classrooms (seeds 3–17; two that share a speaker with the test set were only used for checks). Result: classmates rejected 71 → 88 % (near) and 71 → 93 % (near-weak), teacher WER 14.6 → 14.1 and 19.6 → 19.4, teacher time 94 → 92 % and 91 → 90 %. No case without classmates gained one: the four lectures, the 2-speaker meeting and babble kept their WER and DER exactly.
- **A teacher split in two is merged by voice, not level.** The first rule (within 3 dB of the teacher) merged classmates into the teacher when the teacher walked near the laptop. The merge now needs the clusters' voice centroids within 0.5 (the split teacher measured 0.46, every other pair 0.52–0.98) and turns averaging at least 5 s. lecture-far-weak still merges (DER 10.7 %).

Two more scenarios (`make_classroom.py`, appended so the original four are byte-identical):

| Case | WER | DER | teacher WER (teacher's words) | teacher time | classmates rejected |
|---|---|---|---|---|---|
| classroom-walking: the teacher's middle third is near the laptop (RT60 0.4 s, −22 dBFS) | 20.3 | 12.1 | 12.8 | 96.4 % | 100 % |
| classroom-group: one student near the laptop talks about twice as much as the teacher | 61.7 | 36.1 | (wrong teacher) | 36.4 % | 10.4 % |

- *Walking:* the teacher stays one speaker and the near stretch is not taken for a classmate.
- *Group work:* talk time picks the student as the teacher, here and in all five dev group rooms. A reverberation cue (modulation depth: the far teacher is more reverberant) fixed only one of four dev rooms and was not shipped. Content is not lost: side talk is only a short remark (under 10 s) that is not a question or an answer, so the long stretches of both stay in the notes. The session page has a Teacher selector to correct the roles; the notes are regenerated.
- In the weak classroom, the microphone's self-noise is raised with the speech, so its signal-to-noise ratio stays 5 dB worse than the normal-level copy, and WER stays higher.
- These are synthetic rooms. Real classrooms (several metres, HVAC, students farther away than the laptop) are not measured yet.

### Recorded live instead of imported (tier B)

`record-linux.sh` played two cases in real time into a PulseAudio null sink. The app's capture loop recorded the sink's monitor through cpal → ALSA → PulseAudio, then the normal finalisation ran. This path (spool, resampling, live captions) is the one a real recording takes. No microphone or sound card was involved.

| Case | WER recorded / imported | DER recorded / imported | speakers |
|---|---|---|---|
| meeting-2spk | 2.3 / 1.8 | 8.5 / 7.7 | 2 / 2 |
| meeting-4spk | 3.4 / 3.4 | 9.1 / 8.1 | 4 / 4 |

## What changed and why

- **Sparse chunks: retry in pieces, then a second recogniser** (`crates/dictate-asr/src/longform.rs`). Parakeet sometimes returns only a few words for a chunk with several voices or background talkers; Moonshine, which tier A uses, keeps them (babble: 12.8 % against Parakeet's 39.3 %). A chunk with at least 3 s of VAD speech and fewer than 2.5 words per second of it is decoded again in pieces of about 3 s, each cut at the quietest 20 ms frame within 0.5 s of its target. It is also decoded by Moonshine base, which tiers B and C now install as Parakeet's fallback (`fallback_tiers` in the manifest). The result with more than 1.25 times the original's words wins.
  - Threshold sweep, tier B WER for babble / ES2004a / IS1009a / TS3003a: none 39.3 / 29.7 / 35.9 / 22.0; retry only at 1.5 words/s 35.5 / 28.8 / 34.8 / 21.6; with the fallback at 1.5: 12.8 / 27.0 / 28.0 / 20.9; at 2.0: 12.8 / 27.0 / 28.0 / 17.7; at **2.5: 10.0 / 27.0 / 25.1 / 17.7**; at 3.0 the same as 2.5 with a slower ASR stage; with every chunk checked, ES2004a got worse (27.5). Every clean case was unchanged at every setting, and insertions rose by at most 5 words per meeting.
  - The combination beats either model alone: Moonshine on its own scores 37.0 / 27.7 / 19.4 % on AMI and Parakeet 28.8 / 34.8 / 21.6 %.
  - Cost: the ASR stage on AMI went from 33–43 s to 43–82 s per 10 minutes. End-to-end RTF stays at 0.26–0.55.
- **Optional overlapped-speech pass** (`crates/dictate-worker/src/overlap.rs`, off unless the `voxlock-int8` model is installed). For every region where the diarizer has two or more speakers for at least 0.4 s, each of those speakers is extracted with VoxLock (target-speaker extraction), enrolled from up to 6 s of that speaker's speech where nobody else talks. Each extracted voice is transcribed separately. Measured on tier B (before the fallback above, the first version replaced a region's words with the extracted ones):
  - *The diarizer finds little overlap.* The pyannote first pass finds 53–61 % of the reference overlap on ES2004a and IS1009a. Re-clustering then gave the shorter of two overlapping turns the other speaker's label, since its windows contain both voices, and only 11–13 % was left. `recluster::keep_overlaps` moves such a turn back to the label its first-pass speaker got away from overlap, which keeps 30–36 %. It raised DER on babble (44.4 → 47.7 %) and IS1009a, so it only runs together with the overlap pass.
  - *Words recovered, WER not lower.* Counting matching words regardless of order, recall went from 69.3 to 71.7 % on IS1009a and from 72.7 to 73.5 % on ES2004a: deletions fell (345 → 307 on IS1009a) but substitutions rose about as much (77 → 116). WER was 29.3 / 35.2 / 21.6 % on AMI against 28.8 / 34.8 / 21.6 % without the pass, and babble was 39.3 %. Extracted voices are imperfect, and with two voices in a region, scoring against a single interleaved reference turns order differences into substitutions. Writing the overlapped words grouped per speaker instead of in time order changed WER by at most 0.5 points.
  - *Cost.* The ASR stage doubled on AMI (36 → 73 s and 50 → 96 s per 10 minutes), and processing before notes took about 40 % longer.
  - *Adding only what the main pass missed.* The current version keeps the main words and adds an extracted word only when no main word nearby has the same text. With the fallback in place it still raised WER: babble 10.0 → 11.8 %, AMI 27.0 / 25.1 / 17.7 → 30.9 / 26.8 / 17.7 %. Deletions fell (IS1009a 211 → 163) but substitutions rose more (86 → 142): the extracted voices still carry the other speaker's words or distortions.
  - The spec (§5.5) keeps this behind a flag until it lowers WER, so the model is offered in Settings → Models but no tier installs it.

- **Diarization: second-stage re-clustering** (`crates/dictate-diar/src/recluster.rs`). Sherpa's clustering has one global threshold, and on the dev meetings it was a knife edge: 0.5 split one speaker into two, 0.6 merged two real speakers. The pyannote first pass now provides turn boundaries only. Each turn is cut into about 3 s windows, which are embedded with **3D-Speaker CAM++** (it replaces WeSpeaker ResNet34). The windows are clustered with average linkage at a cosine distance of 0.7. Two choices were compared offline on a separate dev set (different LibriSpeech speakers, seed 11) and then checked on the test set and AMI above:
  - *Embedding model.* CAM++, TitaNet-large, ResNet293 and WeSpeaker CAM++ were compared; CAM++ was best overall and clearly best under babble.
  - *Small clusters.* On real meetings, average linkage leaves stray clusters of one or two windows: coughs, laughs and fragments of crosstalk. AMI ES2004a found 12 speakers instead of 4. A cluster with less than max(10 s, 3 %) of the speech joins its nearest large cluster, unless it holds an entire first-pass turn of at least 5 s. That exception keeps a participant who only says a sentence or two; the eval's format cases have one who speaks for 9 s.
  - Result: speaker confusion went to 0 on every clean LibriSpeech meeting (it was 3.6–14.8 s). Under babble it fell from 25–38 s to 3–4 s. The 4-speaker meeting finds 4 speakers instead of 5. Two of the three AMI meetings find their 4 speakers; the third (TS3003a) finds the one participant who speaks 96 % of the time.
- **Chunk barriers for Parakeet** (previous change, kept): a speaker change where the diarizer leaves a gap of at least 100 ms becomes a hard chunk cut, even with no VAD pause. Overlap starts are soft barriers, kept only if a VAD pause lies within ±1 s. Babble WER went from 52.4 % to 35.5 %. With the new diarizer's turns it is 39.3 %.
- **Scoring:** reference turns are trimmed to speech, and filler words are ignored.

## Known weaknesses

- **Overlapped speech on real meetings.** AMI WER is 18–27 %, and deletions still dominate. 27 % of reference words in ES2004a and IS1009a fall where two or more people talk at once, yet 55–70 % of the deleted words do. A single-channel recogniser transcribes at most one voice there, while the reference contains every voice. The optional VoxLock pass (above) recovers some of those words but has not lowered WER. Two things limit it: the diarizer detects about a third of the overlap, and the extracted voices are imperfect.
- **AMI IS1009a** still has 22–30 s of speaker confusion. Its speakers overlap a lot, and the re-clustering windows straddle speaker changes.
- **Classmates.** 7–12 % of classmate time in the synthetic classrooms is still labelled as the teacher: remarks under about 1 s, and remarks at the teacher's level. In group work the teacher is guessed wrong (see above). All of this is synthetic.
- All numbers come from one cloud VM, not the §13 laptops. RTF includes about 20 s of LLM notes per case.

## To do

- Probe and final-pass timings on the §13 reference machines.
- The Opus 16 vs 24 kbps WER delta (spec §6).
- A CI job that runs a short subset on release candidates and fails on a regression of more than 10 % (spec §13). It needs cached models in CI.
