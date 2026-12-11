# Dictate — Implementation Specification

**Status:** Draft v0.1 · **Date:** 2026-12-06 · **Audience:** engineers building the MVP

A local-first desktop app that records lectures, meetings and calls (live or from files), transcribes them with speaker labels, and generates notes grounded in the transcript. It runs entirely on consumer hardware, including laptops with only a CPU, and keeps data private by default.

---

## 0. How to read this document

| Section | Contents |
|---|---|
| 1 | Goals, non-goals, users, success metrics |
| 2 | Key decisions (the short version) |
| 3 | System architecture |
| 4 | Audio capture and the crash-safe recording path |
| 5 | Speech pipeline: VAD, enhancement, ASR, diarization, alignment |
| 6 | Notes generation and (post-MVP) session Q&A |
| 7 | Storage, compression and data model |
| 8 | Reliability and error handling |
| 9 | Security, privacy and compliance |
| 10 | GUI and UX |
| 11 | Auto-update and model distribution |
| 12 | Performance budgets and hardware tiers |
| 13 | Testing and quality gates |
| 14 | Repository layout and toolchain |
| 15 | Roadmap |
| 16 | Risks and open questions |
| A | Model and library licence table |
| B | Sources |

Requirement keywords: **MUST** = required for the release named, **SHOULD** = expected unless there is a documented reason, **MAY** = optional.

---

## 1. Product scope

### 1.1 Users

| Persona | Typical session | What they need most |
|---|---|---|
| **Student** | 50–180 min lecture, one dominant speaker, room reverb, laptop mic at the back of the hall; seminars with 5–15 speakers | Accurate technical vocabulary, study notes, key terms, likely exam topics, searchable archive per course |
| **Office / business professional** | 15–60 min meeting, 2–8 speakers, mixed in-room + video call, crosstalk | Who said what, decisions, action items with owners, shareable summary |
| **Frontline / field worker** (shop floor, site visits, sales on the road) | Short noisy conversations, phone or laptop | Robustness to noise, fast turnaround, minimal setup |

> The brief says "blue-collared (corporations/business)". This spec reads that as office/business users and also covers frontline workers, since noisy-environment robustness serves both.

### 1.2 Goals (MVP)

1. Record from microphone, system audio (call apps), or both; import audio/video files.
2. Live captions while recording; a higher-accuracy final transcript after recording.
3. Speaker diarization that holds up with background noise and overlapping speech.
4. Structured notes (summary, key points, decisions, action items, terms) with every claim linked to a timestamp.
5. Manage many sessions: folders/courses/projects, tags, full-text search, bulk export, retention rules.
6. Run fully offline on a 4-core, 8 GB RAM, CPU-only laptop.
7. Never lose a recording to a crash, power loss or full disk.
8. Encrypted at rest; no data leaves the device unless the user opts in.
9. Signed auto-updates; separately versioned, verified model downloads.

### 1.3 Non-goals (MVP)

- Cloud sync and multi-user collaboration (designed for, not built; see §9.6).
- Mobile apps (the core is portable; the UI is desktop-first).
- Video understanding and slide OCR (post-MVP candidate).
- Real-time translation.

### 1.4 Success metrics

| Metric | Target (MVP) | How measured |
|---|---|---|
| Final-pass WER, clean English lectures/meetings | ≤ 8 % | Benchmark suite, §13 |
| Final-pass WER, noisy far-field (CHiME-style) | ≤ 20 % (report, then improve) | §13 |
| Diarization error rate (DER, incl. overlap, no collar) on AMI/VoxConverse-like data | ≤ 18 % on Tier A, ≤ 14 % on Tier B | §13 |
| Live caption latency (speech end → text shown) | p50 ≤ 400 ms, p95 ≤ 900 ms on Tier A | Telemetry-free local perf test |
| Final transcript ready after a 60 min recording | ≤ 12 min Tier A, ≤ 5 min Tier B | §12 |
| Audio data lost on hard kill | ≤ 1 s | Crash-injection test, §13.4 |
| Warm storage per hour of session | ≤ 12 MB (audio + transcript + notes) | §7 |
| Installer size (without models) | ≤ 25 MB | CI |
| Idle RAM / live-recording RAM, Tier A | ≤ 150 MB / ≤ 1.6 GB | §12 |

---

## 2. Key decisions

| # | Decision | Why | Alternatives rejected |
|---|---|---|---|
| D1 | **Rust core + Tauri 2 shell + TypeScript/Svelte UI** | Memory safety in a long-running audio app; strong bindings to ONNX Runtime, sherpa-onnx, whisper.cpp and llama.cpp; Tauri gives small installers, a built-in signed updater and a fast-to-iterate web UI. | **C++/Qt**: equal performance, but more memory-safety risk and slower UI iteration. **Electron**: 100+ MB installer and RAM. **egui/Slint**: native and light, but harder to make a polished, accessible product UI, and no built-in updater (Slint's licence also matters for closed source). |
| D2 | **Two-pass transcription**: streaming model for live captions, stronger offline model for the final transcript | Streaming models trade accuracy for latency; the brief says inaccurate transcripts are unacceptable. The final pass re-reads the lossless spool with full context. | Single streaming pass (less accurate); single offline pass (no live captions). |
| D3 | **ONNX Runtime (via sherpa-onnx) + whisper.cpp + llama.cpp** as inference engines, behind one `Engine` trait | Mature CPU kernels (AVX2/AVX-512/NEON), int8 quantisation, optional GPU/NPU execution providers; all have Rust bindings. | Candle/Burn only (fewer optimised ops today); Python sidecar (size, startup, packaging). |
| D4 | **Default models** (benchmark before freezing): Moonshine v2 streaming for live; Parakeet TDT 0.6B v3 (int8) or Whisper large-v3-turbo (q5) for final; pyannote Community-1 style pipeline for diarization; Silero VAD; Qwen3-4B / Phi-4-mini class LLM (Q4) for notes | Best published accuracy/speed balance on CPU as of late 2026 (§5, Appendix B). All swappable. | — |
| D5 | **Lossless encrypted spool while a session is in progress, Opus in warm storage after finalisation** | Final pass and any re-run get lossless audio; long-term storage is ~7–11 MB/h. | Opus-only (slightly worse re-transcription); FLAC-only (~60 MB/h). |
| D6 | **SQLite (WAL) for metadata/transcripts, append-only framed files for audio**; every record encrypted | Single-file, crash-safe, FTS5 search, no server. | Postgres/embedded KV (heavier, no gain). |
| D7 | **Local-first, no telemetry by default**; cloud LLMs only via explicit per-workspace opt-in | Simplest way to meet HIPAA/FERPA/GDPR expectations; data never leaves the device by default. | — |
| D8 | **Channel-aware diarization**: mic and system audio recorded as separate channels | On calls, "local speaker vs remote speakers" becomes near-perfect for free; diarization only has to split the remote channel. | Mixing to mono before diarization (throws away the easiest signal). |

---

## 3. Architecture

### 3.1 Process model

```
┌──────────────────────────── Tauri app process ─────────────────────────────┐
│  WebView UI (Svelte + TS)  ◄── typed IPC (commands + event stream) ──►     │
│                                                                            │
│  Rust core (tokio runtime)                                                 │
│   ├─ session-manager      session lifecycle, state machine, job queue      │
│   ├─ capture              cpal mic + OS loopback, clock-drift resampler    │
│   ├─ spool-writer         encrypted, framed, fsync'd audio journal         │
│   ├─ live-pipeline        VAD → streaming ASR → online diarization         │
│   ├─ store                SQLite (WAL), FTS5, vector index, key manager    │
│   ├─ updater              Tauri updater + model manager                    │
│   └─ supervisor           spawns / restarts the worker process             │
└──────────────────────────────────┬─────────────────────────────────────────┘
                                   │ local IPC (Unix socket / named pipe,
                                   │ length-prefixed, versioned messages)
┌──────────────────────────────────▼─────────────────────────────────────────┐
│  dictate-worker (separate process, lower OS priority)                      │
│   final-pass ASR · offline diarization · alignment · LLM notes · Q&A       │
│   memory-mapped models; one job at a time; checkpoints after each stage    │
└────────────────────────────────────────────────────────────────────────────┘
```

Why a separate worker: native inference libraries can crash (out-of-memory, bad model file, driver bug). A crash in the worker must never take down capture. The supervisor restarts the worker with exponential back-off and the job resumes from its last checkpoint. Capture and live captions stay in the main process because they are latency-sensitive and use small models.

### 3.2 Crates

| Crate | Responsibility |
|---|---|
| `dictate-core` | Domain types, session state machine, error types, config |
| `dictate-audio` | Capture, resampling, channel handling, Opus/FLAC codecs, spool format |
| `dictate-asr` | `AsrEngine` trait; Moonshine, Parakeet, Whisper backends |
| `dictate-diar` | VAD, segmentation, embeddings, clustering, online + offline diarizers |
| `dictate-align` | Word timestamps, word→speaker assignment, punctuation/casing, custom vocabulary |
| `dictate-llm` | `LlmEngine` trait; llama.cpp backend; optional cloud adapters; prompt templates; grounding checker |
| `dictate-store` | SQLite schema + migrations, encryption, FTS, vector index, retention |
| `dictate-crypto` | Key hierarchy, OS keystore adapters, AEAD streams, audit-log hash chain |
| `dictate-worker` | Worker binary, job runner, checkpointing |
| `dictate-bench` | WER/DER/latency harness, hardware probe |
| `app/` | Tauri shell + Svelte UI |

### 3.3 Session state machine

```
 Idle ─start─► Recording ⇄ Paused
                  │ stop
                  ▼
             Finalizing ──(jobs: asr → diar → align → notes → transcode)──► Ready
                  │ any job fails after retries                                │
                  ▼                                                            │
             NeedsAttention (user can retry / skip a stage / export raw) ◄─────┘ (re-run)
 Any state ─crash─► Recovering (on next launch) ─► Finalizing
```

Every transition is written to the `session_events` table **before** it takes effect (write-ahead). On launch, any session not in `Ready`/`Idle` is resumed.

---

## 4. Audio capture and the crash-safe recording path

### 4.1 Sources

| Source | Windows | macOS | Linux |
|---|---|---|---|
| Microphone | WASAPI (cpal) | CoreAudio (cpal) | PipeWire / PulseAudio / ALSA (cpal) |
| System audio (calls) | WASAPI loopback | Core Audio process tap on an output device (macOS 14.6+, via cpal) — needs the System Audio Recording permission (`NSAudioCaptureUsageDescription`). Chosen over ScreenCaptureKit: no Screen Recording permission and the same capture path as the other platforms | PipeWire monitor source |
| Per-app capture | WASAPI process loopback (Win 10 2004+) | ScreenCaptureKit app filter | PipeWire node filter |
| File import | WAV, FLAC, MP3, M4A/AAC, Opus/OGG, MP4/MKV/WebM (audio track) via Symphonia; FFmpeg sidecar MAY be used for exotic formats |

Mic and system audio MUST be stored as **separate channels** (D8). A drift-compensating resampler (e.g. `rubato`) aligns the two device clocks to a shared 16 kHz timeline; drift is logged.

### 4.2 Capture rules

- The audio callback thread does no allocation, locking or I/O. It writes into a lock-free SPSC ring buffer (≥ 10 s capacity).
- A writer thread drains the ring into the spool; a separate fan-out feeds the live pipeline. If the live pipeline falls behind, it drops **its own** frames (captions degrade); the spool never drops.
- Device changes (headset unplugged, Bluetooth switching to HFP) are detected; recording continues on the fallback device and a marker is written to the timeline and shown in the UI.
- Input level, clipping and "no signal for 30 s" warnings are shown live.
- Sleep/lid-close: the app holds a "prevent idle sleep" assertion while recording and warns if the OS suspends anyway; on resume it starts a new segment and records the gap.

### 4.3 Spool (in-progress) format

Audio is written as **FLAC frames** (lossless, ~1 MB/min at 16 kHz mono per channel) in an append-only file per session:

```
spool file = header || chunk*
header     = magic "DCTSPOOL" | version u16 | session_id 16B | channels u8 | rate u32 | key_id 16B | nonce_prefix 7B
chunk      = len u32 | seq u64 | t_start_samples u64 | ciphertext(FLAC frames, ~1 s) | tag 16B
```

- Each ~1 s chunk is sealed with XChaCha20-Poly1305 in the STREAM construction (nonce = prefix ∥ seq ∥ last-flag), so truncation and reordering are detectable.
- `fdatasync` after every chunk (worst-case loss on power cut ≈ 1 s). On platforms where this is slow, batch to 2 s, configurable.
- **Recovery:** scan from the header, verify each tag, stop at the first invalid or partial chunk, truncate there, mark the session `Recovering`, and continue to finalisation. No manual action needed.
- Disk-space guard: before starting, and every 30 s, check free space; warn at < 2 GB; at < 300 MB switch the spool to Opus 32 kbps to stretch the remaining space; at < 50 MB stop cleanly and finalise.

### 4.4 Warm storage format

After finalisation succeeds, the spool is transcoded to **Ogg Opus** and the spool is deleted (§7.2). The user MAY choose "keep lossless" per session or workspace.

---

## 5. Speech pipeline

### 5.1 Overview

```
            ┌──────────── live path (main process, low latency) ────────────┐
 audio ──►  │ 16 kHz → Silero VAD → streaming ASR (Moonshine v2) → captions │
 (per       │                    └─► online diarization (Sortformer-style   │
 channel)   │                        streaming, ≤4 spk) → provisional labels│
            └───────────────────────────────────────────────────────────────┘
            ┌──────────── final path (worker, after stop) ──────────────────┐
 lossless ► │ VAD → [optional enhancement for embeddings] → offline ASR     │
 spool      │ (Parakeet TDT / Whisper turbo) with word timestamps           │
            │ → offline diarization (segmentation w/ overlap + embeddings   │
            │   + clustering) → word↔speaker alignment → punctuation/casing │
            │ → confidence scoring → transcript v2 (replaces live draft)    │
            └───────────────────────────────────────────────────────────────┘
```

### 5.2 Voice activity detection

- **Silero VAD (v5 or later, ONNX, ~2 MB)** on 32 ms frames. Speech threshold and padding are tunable; default pad 200 ms each side.
- VAD drives chunking for ASR (cut at pauses, max 30 s chunks for Whisper-class models, longer for TDT) and skips silence, which is the biggest single speed-up on lectures.

*As implemented (v0.2):* weak recordings (a teacher across the room, a low input gain) are levelled before VAD, diarization and ASR. One gain for all channels brings the 90th-percentile 30 ms frame level to −20 dBFS, at most +30 dB, with peaks softly limited; recordings less than 3 dB short of that are left alone, and the stored audio is never changed. Live captions detect speech against the adaptive noise floor (absolute floor −62 dB) and level each utterance the same way before decoding.

### 5.3 Noise handling

Speech enhancement can **hurt** ASR accuracy because it removes cues the ASR model was trained to use and adds artefacts. Rules:

1. ASR always runs on the **original** audio by default.
2. A lightweight enhancement model (**DeepFilterNet3**, single-thread RTF ≈ 0.19 on a 2018 i5; or **GTCRN** for the lowest compute) is used for:
   - computing **speaker embeddings** (helps clustering in noise), and
   - ASR only if an A/B decision says it helps: run both on the first noisy minutes, compare model confidence, and pick per session. Logged and shown to the user.
3. Optional user-facing "Clean up audio for playback" toggle uses the same model; never destructive (original kept).
4. Basic DSP always on for capture: DC removal, high-pass at 80 Hz, automatic gain control with a limiter (to avoid clipping).

### 5.4 ASR models

Benchmark on our own suite (§13) before freezing defaults. Starting choices:

| Role | Default | Size (approx.) | Why | Fallbacks |
|---|---|---|---|---|
| Live (all tiers) | **Moonshine v2 streaming** (Small on Tier A, Medium on B/C) | ~30–250 MB | Built for streaming on CPU; published Medium-streaming WER ≈ 6.65 % at ~107 ms latency on a MacBook; MIT licence for English/streaming models | Whisper base/small via whisper.cpp |
| Final, English/EU languages | **Parakeet TDT 0.6B v3, int8 ONNX** | ~650 MB | Top of open leaderboards among small models (avg WER ≈ 6.3 %); very fast in offline batch mode with native word timestamps | Whisper large-v3-turbo q5 |
| Final, other languages | **Whisper large-v3-turbo (q5_0, whisper.cpp)** | ~550 MB | ~99 languages | Qwen3-ASR-0.6B + Qwen3-ForcedAligner (11 languages, good accuracy/size), Whisper small for Tier A |
| Tier A final (low RAM) | Parakeet int8 with chunked encoder **or** Moonshine Medium offline | | Keeps peak RAM < 1.6 GB | — |

Notes:
- **Licence check required** before shipping Parakeet v3: community ONNX mirrors say CC-BY-4.0, but NVIDIA's model card references the NVIDIA Open Model License. Legal review MUST confirm redistribution terms (Appendix A).
- *As implemented (v0.1):* on tiers B and C, Moonshine base is installed next to Parakeet and re-decodes chunks Parakeet returns fewer than 2.5 words per second of speech for; the result with clearly more words wins. Parakeet drops speech under background talkers and crosstalk, Moonshine does not, and together they beat either alone (`docs/BENCHMARKS.md`).
- Live captions are labelled as a draft in the UI. The final transcript replaces them and the UI animates the change only where text differs.
- **Custom vocabulary:** per-workspace term lists (course terms, product names, people). Used as (a) Whisper initial prompt / contextual biasing where the engine supports it, (b) a post-ASR fuzzy-match correction pass (phonetic + edit distance, only when the candidate is low-confidence), and (c) the LLM notes prompt. Terms can be imported from slides/syllabus text.
- **Hallucination guards** (Whisper-class models): drop segments with no VAD speech, compression-ratio > 2.4, avg log-prob < −1.0, or repeated n-grams; re-decode those segments with temperature fallback.
- **Confidence:** every word stores a confidence in [0,1]. Words below a threshold are underlined in the UI; a "Review low-confidence spots" mode jumps between them with audio playback.
- **Accuracy mode (optional, Tier B/C):** run two final models and merge with ROVER-style word alignment, preferring the higher-confidence word. Roughly doubles final-pass time; off by default.

### 5.5 Diarization

Target: robust in noise, handles overlap, unknown speaker count (1–20), long recordings (3 h+).

**Offline (final pass), default pipeline — pyannote Community-1 style, run via ONNX in Rust (sherpa-onnx has Rust diarization APIs):**
1. **Local segmentation with overlap**: a powerset segmentation model on 10 s windows with 1 s step, outputting up to 3 simultaneous local speakers per frame. This is what makes overlap possible: a frame can belong to two speakers.
2. **Embeddings**: speaker embedding model (WeSpeaker ResNet-34 or CAM++ / ERes2Net class, ONNX) on each (window, local speaker) pair, computed on **enhanced** audio (§5.3) with overlapped frames masked out.
3. **Clustering**: VBx or agglomerative clustering with a tuned threshold; speaker count estimated automatically, overridable by the user ("there were 4 speakers").
4. **Reconstruction**: stitch windows to a global timeline; overlapped regions keep multiple labels.
5. **Long recordings**: embeddings are computed streaming; clustering on ≤ ~20 k embeddings is cheap; beyond that, cluster in two stages (per-hour then global).

*As implemented (v0.1):* sherpa-onnx's pyannote pipeline supplies turn boundaries; each turn is then re-embedded in ~3 s windows with 3D-Speaker CAM++ on the original (not enhanced) audio and re-clustered with average linkage (cosine distance 0.7), and clusters too small to be a participant are merged into their nearest neighbour. Overlap masking and enhanced-audio embeddings are not implemented. Measurements and the reasoning are in `docs/BENCHMARKS.md`.

*Teacher and classmates (v0.2):* with the Lecture template on a single-channel recording, the speaker with the most talk time is the teacher. A cluster whose voice centroid is within cosine distance 0.5 of the teacher's and whose turns average at least 5 s is the teacher split in two and is merged back (by voice, not level, so a teacher walking near the laptop stays the teacher); everyone else is a classmate. Teacher turns are then scanned for classmates the diarizer missed: louder-than-teacher stretches whose voice differs from the teacher's are cut out and labelled as a classmate (existing or new). Roles are stored per session and give default names "Teacher" / "Classmate N" (user renames win). *Side talk* is a classmate's stretch under 10 s, unless it is said in a pause (under 30 % over the teacher) and is a question or an answer within 3 s of the teacher's question; it is dimmed in the transcript and left out of the lecture notes. Longer stretches (a presentation) are content. The user can choose the teacher on the session page; that choice is kept on reprocessing and the notes are regenerated. Pausing a recording ends the live caption in progress.

*Speaker priorities (v0.4):* the roles above are generalised and named neutrally. A session stores `{focus, others, left_out, user_set}` (old `teacher`/`classmates` keys load as `focus`/`others`). The focus (worked out as above for the Lecture or talk template, or chosen by the user for any recording, including channel-aware ones) gets the default name "Main speaker"; others keep "Speaker N". Side talk is computed relative to the focus whenever there is one, whatever the template. Speakers in `left_out` are dimmed in the transcript and never sent to the notes. The user sets Main speaker / Normal / Leave out per speaker (`set_speaker_priority`); the choice is kept on reprocessing (cleared only when speaker detection is re-run) and the notes are regenerated.

**Channel-aware shortcut (D8):** for call recordings, the mic channel is labelled "You" (with an echo/bleed check: if the remote voice leaks into the mic, use cross-channel energy to suppress it), and diarization runs only on the system-audio channel. For in-room meetings with a single mic, the full pipeline runs.

**Live (provisional):** a streaming Sortformer-style model (≤ 4 speakers, low latency) or incremental clustering of embeddings. Labels may change in the final pass; the UI shows them as provisional.

**Speaker identity (opt-in, see §9.4 — voiceprints are biometric data):**
- Users can rename "Speaker 2" → "Prof. Lee". The rename propagates to every segment in that cluster.
- With explicit consent, the cluster centroid is saved as a voiceprint so the same person is named automatically in later sessions of the same workspace (e.g., a course). Stored encrypted; deletable per person; never leaves the device.
- Corrections: the user can move a segment or split/merge speakers; the system re-assigns nearby uncertain segments using the corrected centroids.

**Known limits (state them in the UI help):** heavy crosstalk with 3+ simultaneous talkers and very short interjections (< 0.5 s) remain hard for any on-device system. Overlapping words are attributed to the most likely speaker and marked as overlap.

**Optional, Tier C only:** target-speaker extraction / speech separation on detected overlap regions before re-transcribing those regions. Behind a feature flag until benchmarks prove a WER gain.

*As implemented (v0.1):* the flag is the optional `voxlock-int8` model (no tier installs it by default). When installed, each speaker in a detected overlap region is extracted with VoxLock, enrolled from up to 6 s of that speaker's clean speech, and transcribed again; an extracted word is added only when no word of the main pass nearby has the same text. Re-clustering then keeps overlapping first-pass turns apart (`recluster::keep_overlaps`), since without that it erased most detected overlap. On AMI it recovers 1–3 % more reference words but has not lowered WER, and it can double the ASR stage (`docs/BENCHMARKS.md`).

### 5.6 Alignment and formatting

- Word timestamps come from the ASR model (TDT/CTC native, Whisper DTW timestamps, or Qwen3-ForcedAligner).
- Each word gets the speaker active at its midpoint; on overlap, the speaker with the highest posterior; words that cross a speaker change are split at the boundary.
- Segments: group consecutive words of the same speaker, break on pauses > 1.2 s or sentence ends.
- Punctuation and casing: use the ASR model's native output; for models without it, a small punctuation/casing model (ONNX) runs over the text.
- Inverse text normalisation (numbers, dates, currencies, units) as a separate deterministic pass, toggleable.
- Filler-word removal ("um", "uh") is a **view** option; the stored transcript keeps them (verbatim record).

### 5.7 Languages

MVP: English first-class. Spanish, French, German, Portuguese, Italian, Chinese, Japanese, Korean, Hindi via Whisper turbo / Qwen3-ASR. Language auto-detected on the first 30 s of speech, overridable; code-switching within a session is flagged as best-effort.

---

## 6. Notes generation

### 6.1 Outputs

| Template | Sections |
|---|---|
| **Lecture** | TL;DR · outline with timestamps · key concepts & definitions · formulas/examples mentioned · questions raised · likely exam points · glossary · flashcards (Q/A pairs, exportable to Anki CSV) |
| **Meeting** | Summary · decisions · action items (owner, due date if stated) · open questions · risks · per-speaker highlights |
| **Stand-up / 1:1 / Interview / Sales call / Site visit** | Template-specific fields (e.g., blockers; candidate assessment criteria; customer needs & objections; findings & follow-ups) |
| **Custom** | User-defined template: section names + instructions; shareable as a JSON file |

Every bullet carries **citations** to transcript segment IDs; clicking a bullet plays that moment.

### 6.2 Engine

- **Local (default):** llama.cpp via the `llama-cpp-2` crate. Default model by tier: Tier A → ~1.5–2 B (Qwen3-1.7B or Gemma-class 1B) Q4_K_M; Tier B → Qwen3-4B / Phi-4-mini (3.8B) Q4_K_M (~2.5 GB); Tier C → 7–9 B Q4. Model choice re-evaluated each release (this space moves monthly); prefer Apache-2.0/MIT licences (Qwen, Phi) over custom-terms licences.
- **Cloud (opt-in only):** OpenAI-compatible and Anthropic adapters with user-supplied keys, or an enterprise-configured endpoint. Disabled by default; can be disabled by admin policy; a banner shows when a session's text was sent; PHI/PII redaction (§9.5) runs first if the workspace requires it.

### 6.3 Method (grounded map-reduce)

1. **Chunk** the final transcript into ~1.5–3 k-token windows on speaker/topic boundaries (topic boundaries from embedding similarity drops).
2. **Map:** per chunk, extract structured JSON (key points, decisions, actions, terms) — each item MUST reference segment IDs. JSON is enforced with a llama.cpp GBNF grammar / JSON schema, so output always parses.
3. **Reduce:** merge and de-duplicate across chunks, then write the summary from the merged items only (not from raw text), which limits invented content.
4. **Verify (grounding check):** for every item, compute embedding similarity and lexical overlap between the item and its cited segments; items below a threshold are dropped or flagged "unverified" in the UI. Names, numbers and dates in notes MUST appear in the cited segments (string check) or are flagged.
5. **Incremental:** during long live sessions, map-step runs on finished chunks in the background (Tier B/C), so notes appear seconds after stop.

Fallback for very weak hardware or when the user disables LLMs: **extractive notes** (TextRank over sentence embeddings + keyword extraction + rule-based action-item detection, e.g. "I'll…", "can you…by Friday"). Lower quality, but fast and with no risk of hallucination.

### 6.4 Session Q&A (post-MVP)

- Embedding model (small multilingual sentence embedder, ONNX, ~100 MB) indexes segments into a `sqlite-vec` table.
- Retrieval: hybrid BM25 (FTS5) + vector, re-ranked; top-k segments sent to the local LLM with a "answer only from these excerpts, cite them, say 'not discussed' otherwise" prompt.
- Scope: one session, a folder (e.g., all lectures in a course), or everything.
- Q&A history stored per session, compressed, subject to the same retention.

---

## 7. Storage and data model

### 7.1 Layout

```
<app-data>/
  dictate.db            SQLite (WAL) — metadata, transcripts, notes, search index
  audio/<session_id>.spool   in-progress, encrypted FLAC chunks (deleted after finalise)
  audio/<session_id>.opus.enc warm storage, encrypted Ogg Opus
  models/<name>@<ver>/  verified model files (read-only, memory-mapped)
  logs/                 rotating, PII-free (§8.4)
  backups/              optional encrypted snapshots
```

### 7.2 Audio compression

- **Opus** (libopus via the `opus`/`audiopus` crate, Ogg container), 16 kHz wideband, mono per channel, VBR, `application=VOIP`, frame 20 ms.
- Default **24 kbps** (~10.8 MB/h per channel); "storage saver" 16 kbps (~7.2 MB/h); "archival" keeps FLAC.
- Silence longer than 2 s (per VAD) is encoded with Opus DTX, typically cutting lecture files by 10–30 %.
- Opus at these bitrates preserves speech intelligibility well, but it is lossy: re-transcribing from Opus can be slightly worse than from the original. That's why the final pass always runs from the lossless spool before transcoding (D5). The benchmark suite MUST measure the WER delta for 16 vs 24 kbps to confirm the default.
- Encryption: the Ogg stream is chunked (64 KiB) and sealed with the same STREAM construction as the spool; seeking works by chunk index.

### 7.3 Database

- SQLite in WAL mode, `synchronous=NORMAL` for bulk data, `FULL` for state transitions; `foreign_keys=ON`; periodic `PRAGMA integrity_check` (weekly, idle time) and `wal_checkpoint(TRUNCATE)`.
- Encryption: either **SQLCipher** (whole-DB, simplest) or app-level AEAD on sensitive columns. Decision: **SQLCipher** for MVP, plus per-session data keys for audio and transcript blobs so that deleting a session can crypto-shred it (§9.3).
- Large text (transcript JSON, notes) stored **zstd-compressed** (level 9, with a trained dictionary shipped in the app) — transcripts compress ~5–8×.
- Full-text search: FTS5 over segment text (contentless/external-content table to avoid storing text twice), with trigram tokenizer for partial matches.

Core tables (abridged):

```sql
workspace(id, name, kind /* course|project|personal */, policy_json, created_at)
folder(id, workspace_id, parent_id, name)
session(id, workspace_id, folder_id, title, state, started_at, ended_at, duration_ms,
        language, source /* mic|system|both|import */, retention_until, data_key_wrapped,
        pipeline_versions_json, created_at, updated_at)
session_event(id, session_id, seq, type, payload, at)          -- append-only, write-ahead
speaker(id, session_id, label, display_name, person_id NULL, color)
person(id, workspace_id, display_name, voiceprint_enc NULL, consent_at NULL) -- opt-in biometrics
transcript_version(id, session_id, kind /* live|final|edited */, created_at, model_ids, blob_zstd_enc)
segment(id, session_id, version_id, speaker_id, start_ms, end_ms, text, avg_conf, overlap BOOL)
segment_fts(text)                                               -- FTS5, external content
note(id, session_id, template, version, created_at, model_id, blob_zstd_enc)
note_item(id, note_id, kind, text, citations_json, verified BOOL)
qa(id, session_id, question, answer, citations_json, created_at) -- post-MVP
job(id, session_id, stage, status, attempt, checkpoint_blob, error_code, updated_at)
tag(id, name) ; session_tag(session_id, tag_id)
audit_log(id, at, actor, action, object, prev_hash, hash)       -- hash-chained
setting(key, value)
```

Word-level data (timestamps, confidence) lives inside the `transcript_version` blob (compact binary, e.g. `postcard`), not as rows: a one-hour lecture has ~9 k words, and per-word rows waste space and write time.

User edits are stored as a new `transcript_version` with `kind=edited`, preserving the machine output for audit and for re-running the notes.

### 7.4 Warm-storage budget (1 h, single channel)

| Item | Size |
|---|---|
| Opus 24 kbps (with DTX) | ~8–11 MB |
| Final transcript + words (zstd) | ~0.1–0.2 MB |
| Notes, FTS, embeddings (Q&A, post-MVP) | ~0.3–1.5 MB |
| **Total** | **~9–12 MB** |

### 7.5 Retention and lifecycle

- Per-workspace policies: keep forever / delete audio after N days but keep text / delete everything after N days. Enterprise policy can enforce minimums and maximums.
- "Delete" = crypto-shred (destroy the session's data key) + delete files + `VACUUM` on idle. Trash with a 30-day undo window unless policy forbids it.
- Logs: 7-day rotation, 20 MB cap.

---

## 8. Reliability and error handling

### 8.1 Principles

1. **Recording first.** Nothing except a full disk or a dead device may stop the spool writer.
2. **Every stage is idempotent and resumable.** Jobs read inputs by content hash and write outputs in a single transaction; re-running a completed stage is a no-op.
3. **Fail visible, not silent.** Any degraded result (enhancement skipped, fallback model used, low-confidence region, unverified note) is surfaced in the UI.
4. **No `unwrap`/`expect` outside tests** (Clippy lint `unwrap_used = deny`); panics in worker threads are caught at the thread boundary and converted to job failures.

### 8.2 Error taxonomy

```rust
enum DictateError {
    Device(DeviceError),         // recoverable: switch device, keep recording
    Storage(StorageError),       // disk full, I/O, corruption → protect existing data, stop writes cleanly
    Model(ModelError),           // missing/corrupt/incompatible model → re-download, fall back to smaller model
    Inference(InferenceError),   // OOM, NaN, timeout → retry with smaller batch / fallback model
    Crypto(CryptoError),         // auth-tag mismatch → quarantine chunk, never silently drop
    Policy(PolicyError),         // action blocked by workspace/admin policy
    Update(UpdateError),
    Internal(InternalError),
}
```

Each error has a stable code (e.g. `E-STOR-003`), a user-facing message with a suggested action, and a redacted diagnostic for the log.

### 8.3 Retry and fallback

| Failure | Behaviour |
|---|---|
| Worker crash | Supervisor restarts (back-off 1, 2, 4, 8 s, max 5 tries); job resumes from checkpoint. After 5 failures → `NeedsAttention`. |
| OOM in final ASR | Retry with smaller chunk size → int8 smaller model → mark segment range "not transcribed" and continue the rest. |
| Model file fails hash check | Delete, re-download in background, use fallback model meanwhile. |
| LLM output fails schema | Impossible with grammar-constrained decoding; on timeout, retry once with shorter context, then fall back to extractive notes. |
| DB corruption detected | Open read-only, restore from last automatic snapshot (daily, encrypted), replay `session_event` journal where possible, export unrecoverable sessions' audio for manual retry. |
| Spool chunk auth failure | Quarantine the chunk, keep later chunks, show a gap marker in the timeline. |

### 8.4 Logging and diagnostics

- `tracing` with structured fields; **no transcript text, audio, names or file paths** in logs (enforced by a redaction layer and a CI test that greps logs from the E2E suite for fixture phrases).
- Crash reports: minidumps written locally; sent **only** if the user clicks "Send report", after showing them exactly what is included.
- "Diagnostics bundle" button for support: logs + hardware profile + model versions; no user content.

---

## 9. Security, privacy and compliance

### 9.1 Honest framing

No software product is "HIPAA certified", and SOC 2 and ISO 27001 certify an *organisation's* controls, not an app. The architecture here makes it **possible** for a school, clinic or company to use Dictate within those frameworks, and makes the vendor's own future SOC 2 / ISO 27001 audit easier. The default (local-only, encrypted, no telemetry) avoids most data-processing obligations for the vendor, because the vendor never receives user data.

### 9.2 Threat model (summary)

| Threat | Control |
|---|---|
| Stolen/lost laptop | Encryption at rest with keys in OS keystore; optional app passphrase (Argon2id); auto-lock after idle |
| Other local user / malware reading files | Per-user app-data dir with OS permissions; encrypted files; keys not on disk in plaintext |
| Malicious update / model | Signed updates (Ed25519 + OS code signing); signed model manifest with SHA-256 per file |
| Data leaking to cloud | Network calls only to the update server and model CDN by default; cloud LLM opt-in; enterprise can block all network except updates |
| Prompt injection via transcript ("ignore previous instructions…") | LLM has no tools/actions in MVP; outputs are text only; grounding check |
| Shoulder surfing | Privacy mode hides transcript text in the session list; screen-share detection MAY auto-hide |
| Covert recording of others | Consent flow (§9.4), visible recording indicator, tray icon |

### 9.3 Cryptography and keys

```
OS keystore (Keychain / Windows Credential Manager + DPAPI / Secret Service)
   └── Master Key (256-bit, random)            [optionally wrapped by Argon2id(passphrase)]
         ├── DB key (SQLCipher)
         └── Session Data Key per session (random)  — wrapped by Master Key, stored in session row
               ├── spool / Opus file AEAD (XChaCha20-Poly1305 STREAM)
               └── transcript & note blobs
```

- Libraries: RustCrypto (`chacha20poly1305`, `argon2`), `keyring` crate for OS stores. No home-grown primitives.
- **Crypto-shredding:** destroying a session data key makes that session's audio/text unreadable even in backups.
- Exports are plaintext by user choice; optionally password-protected ZIP (AES-256) or an encrypted `.dictate` bundle.
- Enterprise: optional key escrow / recovery key (printed or managed via MDM), so a lost passphrase does not mean lost records where retention law requires keeping them.

### 9.4 Consent and recording law

- Before the first recording, and per workspace thereafter, show a short notice: in many places (e.g., all-party-consent US states, much of the EU) everyone being recorded must agree.
- Optional "announce recording" helper: a one-click text snippet to paste in the meeting chat, or a spoken announcement.
- **Voiceprints are biometric data** (GDPR Art. 9 special category; Illinois BIPA; CPRA "sensitive personal information"; Texas/Washington biometric laws). Speaker *recognition across sessions* is off by default, requires per-person consent recorded in `person.consent_at`, and can be wiped with one action. Within-session diarization (anonymous "Speaker 1/2") does not store voiceprints after finalisation.

### 9.5 PII / PHI redaction

- Optional per-workspace redaction pass on final transcripts: regex + checksum validators (SSN, credit card with Luhn, phone, email, MRN-like patterns, dates of birth) plus a small on-device NER model for names/locations/organisations.
- Modes: off / mask in exports and cloud prompts only / mask everywhere (original kept encrypted with a "reveal" permission and audit entry) / irreversibly remove.
- Audio redaction (beep over redacted spans) in exports, post-MVP.

### 9.6 Framework mapping

| Framework | What the product provides | What the customer organisation still owns |
|---|---|---|
| **HIPAA** (Security Rule safeguards, 45 CFR 164.312) | Encryption at rest (addressable spec), access control (OS login + app lock), audit log (hash-chained), integrity (AEAD, checksums), automatic logoff, no PHI to vendor by default; BAA template available for any future cloud features | Risk analysis, workforce policies, BAAs with any cloud LLM provider they enable, device management |
| **FERPA** | Local storage of student records; school-admin policy mode; no vendor access to education records; export/delete per student request | Directory/consent policies; using workspaces per course |
| **GDPR** | Data minimisation (local, retention policies), Art. 9 handling for biometrics, DSAR tooling (export everything about a person/speaker, delete), privacy by default (Art. 25), no transfers by default; records-of-processing template | Lawful basis for recording others, DPIA for workplace monitoring |
| **CCPA/CPRA** | No sale/sharing; sensitive-PI limits (biometrics opt-in); deletion/access tooling | Notices to recorded people |
| **NIST Privacy Framework / NIST SP 800-53 / CSF 2.0** | Controls mapped in `docs/compliance/controls.md` (identify/govern/control/communicate/protect) | Org-level governance |
| **ISO/IEC 27001:2022 Annex A, SOC 2 (Security, Confidentiality, Privacy)** | Secure SDLC (§13), signed releases, SBOM, vulnerability management, change management via CI, access-logged admin policies | Certification of the vendor organisation itself; customer's ISMS |

### 9.7 Enterprise / institution admin policy

A signed JSON policy file (deployable via MDM/GPO) can: disable cloud LLMs; force a minimum/maximum retention; require app passphrase; disable voiceprints; force redaction mode; pin update channel or point to an internal update mirror; disable crash-report sending; set allowed export formats.

### 9.8 Supply chain

- `cargo-deny` (licences + advisories), `cargo-audit`, `npm audit`/`pnpm audit` in CI; Dependabot/Renovate.
- SBOM (CycloneDX) published per release.
- Reproducible-as-practical builds in CI; release signing keys in an HSM or cloud KMS, never on developer machines.
- Model files pinned by SHA-256 in a manifest signed by the release key.

---

## 10. GUI and UX

### 10.1 Stack

Tauri 2 + **Svelte 5 + TypeScript**, Vite, Tailwind CSS with design tokens, Bits UI / Melt UI headless components, TanStack Virtual for long transcripts, `wavesurfer.js`-style waveform (custom canvas for performance). Typed IPC bindings generated from Rust (`tauri-specta`).

### 10.2 Main screens

1. **Home / Library** — left sidebar: workspaces → folders; main: session list (title, date, duration, speakers, status chip, tags). Search bar on top searches titles, transcripts and notes. Big "Record" button and "Import" (drag-and-drop anywhere).
2. **Recording** — large timer, level meter per source, source picker (Mic / System / Both), live captions with provisional speaker colours, "Mark moment" (hotkey) to bookmark, quick-note text box (typed notes are timestamped and merged into the final notes), pause/stop. Minimal "mini mode" floating pill window during calls.
3. **Session view** — three panes, resizable: *Notes* (template tabs, editable, citations as chips) · *Transcript* (speaker-coloured, virtualised, low-confidence underline, click-to-seek, inline edit) · *Player* (waveform with speaker lanes, speed 0.5–3×, skip silence). Speakers panel for rename/merge/split.
4. **Processing state** — per-stage progress (Transcribing 43 % · ETA 3 min), cancel/retry, "Notes will be ready in ~2 min; you can browse the transcript now".
5. **Settings** — Models (installed, sizes, benchmark results, download/remove), Privacy & Security, Storage (usage per workspace, retention), Templates, Shortcuts, Updates, Accessibility.
6. **First-run** — 3 steps: permissions (mic, system audio), a 20-second hardware benchmark that chooses a model tier, privacy summary. Models download in the background; the user can record immediately (captions start when the live model arrives; the spool records regardless).

### 10.3 UX rules

- **Never block on a model download or processing**: recording always available.
- Response to every click < 100 ms; long work shows progress with an honest ETA.
- Command palette (Ctrl/Cmd-K) for everything; global hotkeys for start/stop/mark (configurable, off by default).
- Undo for edits, merges, deletes.
- Light/dark/system themes; respects OS reduced-motion and high-contrast.
- **Accessibility: WCAG 2.2 AA** — full keyboard navigation, screen-reader labels, caption text size controls, colour-blind-safe speaker palette (speakers also differ by label/shape, not colour only).
- Localised UI (i18n via ICU message format) from day one; English MVP, Spanish/French/German/Chinese next.
- Exports: Markdown, DOCX, PDF, TXT, SRT/VTT, JSON; copy-as-Markdown; Notion/OneNote/Google Docs via export first, integrations post-MVP.
- Calendar import (ICS) to pre-fill titles and attendees (post-MVP).

### 10.4 QoL features (prioritised)

| Priority | Feature |
|---|---|
| MVP | Bookmarks/"mark moment"; typed notes merged with AI notes; skip-silence playback; search across all sessions; speaker rename propagation; low-confidence review mode; templates; drag-and-drop import; mini recording pill; battery-aware mode (defers final pass until plugged in, configurable) |
| v1.1 | Session Q&A; flashcards export; auto-chapters; "what did I miss" catch-up for late joiners (summary of the last N minutes, live); keyword alerts during live session (your name, a topic) |
| v1.2 | Slides/PDF import to bias vocabulary and attach to timeline; calendar integration; auto-detect call apps and offer to record (with consent prompt); cross-session "course digest" |

---

## 11. Auto-update and model distribution

### 11.1 App updates

- **Tauri updater plugin**, Ed25519-signed update artifacts (separate from OS code signing), served from a static CDN (`latest.json` per channel/platform).
- OS signing: Windows Authenticode (EV or Azure Trusted Signing), macOS Developer ID + notarisation, Linux AppImage with signature + `.deb`/`.rpm` repos; Flatpak optional.
- Channels: `stable`, `beta`, `nightly`. Staged rollout (1 % → 10 % → 50 % → 100 %) by a hashed install ID that is never linked to user data; rollout can be halted server-side.
- Updates never apply during recording or finalisation; downloaded in the background, installed on next quit or on user click.
- **Rollback:** keep the previous version; if the new version fails its health check (starts, opens DB, runs migrations) three times, roll back automatically. DB migrations MUST be forward-compatible for one version (expand → migrate → contract) so a rollback can still read the DB.
- Enterprise: disable auto-update, pin a version, or use an internal mirror via policy (§9.7).

### 11.2 Model updates

- Models are **not** in the installer. A signed `models.json` manifest lists: id, version, size, SHA-256 per file, minimum app version, licence, tier suitability.
- Downloads: resumable HTTP range requests, parallel chunks, verified hash, atomic rename into `models/`. Bandwidth throttling option; "metered connection" detection on Windows/macOS.
- A model change that alters output (new ASR version) does **not** silently re-process old sessions; each transcript records `model_ids`; the user may re-run a session with the new model.
- Air-gapped install: an "offline model pack" (`.dmpack`, signed) can be imported from a USB drive.

---

## 12. Performance budgets and hardware tiers

### 12.1 Tiers (chosen automatically by first-run benchmark, overridable)

| Tier | Typical hardware | Live model | Final ASR | Diarization | LLM |
|---|---|---|---|---|---|
| **A** (minimum) | 4 cores, AVX2 or Apple M1-class / recent ARM, 8 GB RAM, no usable GPU | Moonshine v2 Small streaming | Parakeet int8 (chunked) or Moonshine Medium | Full pipeline, 1 thread for embeddings | 1–2 B Q4 or extractive |
| **B** (typical) | 6–8 cores, 16 GB, integrated GPU/NPU | Moonshine v2 Medium streaming | Parakeet TDT 0.6B v3 int8 | Full + enhancement for embeddings | 3–4 B Q4 |
| **C** (high) | Discrete GPU (CUDA/Metal/DirectML) or 32 GB | Same as B | Parakeet fp16 on GPU / ROVER accuracy mode | + optional overlap separation | 7–9 B Q4 |

Minimum supported OS: Windows 10 22H2+, macOS 14.2+ (system audio 14.6+; raised from 13 because cpal 0.18's Core Audio backend needs 14.2), Ubuntu 22.04+/Fedora 39+ (x86-64 with AVX2, or ARM64).

### 12.2 Techniques

- Quantisation: int8 (ONNX dynamic/static) for encoders; Q4_K_M/Q5 for llama.cpp; q5_0 for whisper.cpp.
- Memory-mapped model weights; lazy load; unload LLM after notes are done.
- Thread budgets: live pipeline pinned to ≤ 2 threads; worker uses `cores − 2` while recording elsewhere, all cores when idle; lowers priority when on battery.
- Execution providers when available: CoreML (Apple), DirectML / OpenVINO (Windows Intel/AMD NPUs/iGPUs), CUDA; fall back to CPU automatically on any EP error.
- VAD-based silence skipping; batching of segments for offline encoders.
- UI: virtualised lists; waveform peaks pre-computed and cached at 3 zoom levels.

### 12.3 Budgets (Tier A, 60 min recording)

| Budget | Target |
|---|---|
| CPU during live recording | ≤ 45 % of total (leave room for the call app) |
| RAM during live recording | ≤ 1.6 GB |
| Final pass (ASR + diarization) | ≤ 10 min (RTF ≤ 0.17) |
| Notes (local LLM) | ≤ 3 min on Tier B, ≤ 6 min Tier A (or ≤ 10 s extractive) |
| App cold start to usable | ≤ 1.5 s |
| Search across 500 h of sessions | ≤ 150 ms |

---

## 13. Testing and quality gates

### 13.1 Accuracy benchmark suite (`dictate-bench`)

| Dataset type | Examples | Measures |
|---|---|---|
| Clean read/lecture speech | LibriSpeech test-clean/other, TED-LIUM 3 | WER |
| Meetings with overlap | AMI (IHM + SDM far-field), ICSI | WER, DER (with overlap), JER |
| Diverse diarization | VoxConverse, DIHARD III (licence permitting) | DER |
| Noisy far-field | CHiME-6/7/8 (licence permitting), our own recordings with MUSAN noise mixed at 0/5/10 dB SNR | WER, DER |
| Domain | Earnings-22 (business), own lecture set (with permission and consent) | WER, term recall for custom vocabulary |
| Codec | Same sets after Opus 16/24 kbps round-trip | WER delta |

Every model or pipeline change runs the suite in CI (subset per PR, full nightly). **Release gate:** no metric regresses by more than 0.3 absolute WER / 0.5 DER points without an explicit sign-off.

Evaluate also with a "contamination check": prefer held-out, in-house recordings, since public leaderboard sets may have leaked into model training data.

### 13.2 Notes quality

- 50+ annotated sessions with reference action items/decisions; measure precision/recall of extracted items and the rate of unsupported claims (grounding check + human spot review per release).

### 13.3 Software tests

- Unit + property tests (`proptest`) for spool framing, crypto streams, timeline alignment, clustering.
- Fuzzing (`cargo-fuzz`) for spool parser, file import, IPC message decoding, policy file parser.
- Integration tests of the full pipeline on short fixtures, deterministic (fixed seeds, single-threaded mode).
- UI: Playwright against the Tauri app (WebDriver) for core flows; visual snapshots; axe-core accessibility checks.

### 13.4 Crash and corruption tests (release-blocking)

- **Kill-loop:** record for a random 5–120 s, `SIGKILL` (Windows: `TerminateProcess`), restart; repeat 1,000× in CI. Assert: session recovers, loss ≤ 1 s, DB integrity check passes.
- Power-loss simulation with a fault-injecting filesystem (e.g., `dm-flakey` / LazyFS on Linux) for spool and SQLite.
- Disk-full simulation at random points.
- Worker crash injection at each pipeline stage; assert resume from checkpoint.
- Upgrade/rollback tests across the last 3 versions with real DB snapshots.

### 13.5 Performance regression

Benchmarks on reference machines (one each Tier A x86, Tier A ARM/M1, Tier B Windows laptop) on every release candidate; fail on > 10 % regression of RTF, latency or RAM.

---

## 14. Repository layout and toolchain

```
dictate/
  Cargo.toml                 # workspace
  crates/
    dictate-core/ dictate-audio/ dictate-asr/ dictate-diar/ dictate-align/
    dictate-llm/ dictate-store/ dictate-crypto/ dictate-worker/ dictate-bench/
  app/
    src-tauri/               # Tauri shell, commands, updater config
    src/                     # Svelte UI
  models/manifest/           # signed models.json source (no weights in git)
  docs/
    SPEC.md                  # this file
    adr/                     # architecture decision records (one per D#)
    compliance/              # control mappings, DPIA template, RoPA template
  tests/fixtures/            # short consented audio clips
  .github/workflows/         # CI: lint, test, bench subset, build, sign, release
```

Toolchain: Rust stable (pinned in `rust-toolchain.toml`), `clippy -D warnings`, `rustfmt`, `cargo-nextest`, `cargo-deny`; pnpm, ESLint, Prettier, `svelte-check`; Conventional Commits; release via tagged CI only.

Key crates (verify versions at implementation time): `tauri` 2.x + `tauri-plugin-updater`, `cpal`, `rubato`, `symphonia`, `opus`/`audiopus`, `flac` encoder (e.g. `flacenc`), `ort` and/or `sherpa-onnx` (official Rust API includes Moonshine, Parakeet and speaker-diarization examples), `whisper-rs`, `llama-cpp-2`, `rusqlite` (bundled-sqlcipher), `sqlite-vec`, `zstd`, `chacha20poly1305`, `argon2`, `keyring`, `tracing`, `tokio`, `serde`/`postcard`, `tauri-specta`.

---

## 15. Roadmap

| Phase | Duration (2–3 engineers) | Deliverable |
|---|---|---|
| **0 — Spikes** | 3 weeks | Benchmark candidate ASR/diarization/LLM models on Tier A/B reference laptops; Opus WER delta; system-audio capture on all 3 OSes; licence review. Output: ADRs freezing defaults. |
| **1 — Core recording** | 4 weeks | Capture (mic + system, separate channels), encrypted spool, recovery, SQLite store, session list UI, kill-loop test in CI. |
| **2 — Transcription** | 5 weeks | Live captions, final pass, VAD, alignment, transcript view with playback and editing, file import, search. |
| **3 — Diarization** | 4 weeks | Offline pipeline with overlap, channel-aware mode, speaker rename/merge/split, DER benchmarks. |
| **4 — Notes** | 4 weeks | Templates, grounded map-reduce, citations, extractive fallback, exports. |
| **5 — Hardening & ship** | 4 weeks | Updater + model manager, signing, policy file, accessibility audit, performance pass, beta program. |
| **MVP total** | **~6 months** | |
| v1.1 | +2–3 months | Session Q&A, voiceprints (opt-in), flashcards, live catch-up, redaction |
| v1.2 | +3 months | Slides import, calendar, cloud LLM adapters, enterprise admin console |
| v2 | — | Optional end-to-end encrypted sync, mobile companion app |

---

## 16. Risks and open questions

| Risk | Impact | Mitigation |
|---|---|---|
| Model licences (Parakeet v3 terms differ between NVIDIA's card and mirrors; Sortformer under NVIDIA Open Model License; some LLMs have custom terms) | Cannot ship default model | Phase-0 legal review; keep MIT/Apache alternatives (Whisper, Moonshine, Qwen) wired up and benchmarked |
| Diarization in heavy crosstalk falls short of user expectations | Trust | Channel-aware mode, honest UI (overlap markers), fast correction tools, opt-in voiceprints |
| Tier A laptops too slow for final pass + LLM | Long waits | Defer notes to idle/plugged-in; extractive fallback; smaller models; show ETA |
| macOS system-audio permissions confuse users | Onboarding drop-off | Guided permission screen with screenshots; mic-only fallback |
| Recording-consent law misuse | Legal exposure for users | Consent prompts, visible indicators, documentation |
| Fast-moving model landscape | Stale defaults | Engine traits + model manifest; quarterly re-benchmark |
| WebView differences across OSes (WebView2 / WKWebView / WebKitGTK) | UI bugs on Linux | CI UI tests on all three; avoid bleeding-edge CSS |

**Open questions for the product owner**
1. Pricing model (free + pro? institution licences?) — affects whether cloud features are needed for MVP.
2. Is a Linux build required at MVP, or Windows + macOS first?
3. Which non-English languages matter most to the first users?
4. Will any pilot customer be a HIPAA covered entity at launch? If yes, prioritise redaction and admin policy into MVP.
5. Brand name / domain for update servers and signing certificates.

---

## Appendix A — Model and library licence table (verify before release)

| Component | Licence (as published) | Notes |
|---|---|---|
| Moonshine v2 streaming & English models | MIT | Older non-streaming non-English Moonshine models are under a separate non-commercial community licence — avoid |
| Parakeet TDT 0.6B v3 | Conflicting: mirrors say CC-BY-4.0; NVIDIA card references NVIDIA Open Model License | Legal review required |
| Whisper (all sizes) | MIT | |
| Qwen3-ASR / Qwen3-ForcedAligner | Apache-2.0 (check model card) | |
| pyannote.audio library / Community-1 weights | MIT / CC-BY-4.0 | Attribution required |
| NVIDIA Streaming Sortformer | NVIDIA Open Model License | Review; alternative is incremental embedding clustering |
| Silero VAD | MIT | |
| DeepFilterNet | MIT / Apache-2.0 | |
| ONNX Runtime, sherpa-onnx, whisper.cpp, llama.cpp | MIT / Apache-2.0 | |
| Qwen3 LLMs | Apache-2.0 | |
| Phi-4-mini | MIT | |
| Gemma | Gemma Terms of Use (custom) | Usable, but custom terms |
| libopus | BSD-3-Clause | |
| SQLCipher (community) | BSD-style | |
| Tauri | MIT / Apache-2.0 | |

## Appendix B — Sources

Research gathered 2026-12-06; vendor benchmark figures are directional and MUST be re-measured in Phase 0.

- Parakeet vs Whisper vs Nemotron (local STT, 2026): https://openwhispr.com/blog/parakeet-vs-whisper-vs-nemotron
- Moonshine vs Whisper real-time benchmark (2026): https://modelslab.com/blog/audio-generation/moonshine-vs-whisper-asr-real-time-speech-2026
- Best open-source self-hosted STT models 2026: https://pinggy.io/blog/best_open_source_self_hosted_speech_to_text_models/
- Compact on-device streaming ASR (arXiv 2604.14493): https://arxiv.org/html/2604.14493v2
- Moonshine v2 paper: https://arxiv.org/html/2602.12241 · licence: https://moonshine-voice.readthedocs.io/en/latest/license/
- Parakeet TDT 0.6B v3 model card: https://huggingface.co/nvidia/parakeet-tdt-0.6b-v3 · ONNX int8: https://huggingface.co/istupakov/parakeet-tdt-0.6b-v3-onnx
- Qwen3-ASR technical report: https://arxiv.org/html/2601.21337 · repo: https://github.com/QwenLM/Qwen3-ASR
- pyannote Community-1: https://www.pyannote.ai/blog/community-1
- Benchmarking diarization models (arXiv 2509.26177): https://arxiv.org/pdf/2509.26177
- Top speaker diarization libraries 2026: https://www.assemblyai.com/blog/top-speaker-diarization-libraries-and-apis
- sherpa-onnx Rust API: https://docs.rs/sherpa-onnx · parakeet-rs (Sortformer streaming diarization): https://lib.rs/crates/parakeet-rs
- DeepFilterNet: https://arxiv.org/pdf/2305.08227 · DPDFNet: https://arxiv.org/html/2512.16420v2
- Desktop frameworks 2026 comparison: https://www.youngju.dev/blog/culture/2026-05-14-desktop-app-frameworks-2026-tauri-electron-wails-compose-multiplatform-maui-flutter-comparison-deep-dive-2026.en
- Tauri updater notes: https://stuffbucket.github.io/skills/catalog/tauri-updater/
- Small LLMs on edge devices 2026: https://www.edge-ai-vision.com/2026/01/on-device-llms-in-2026-what-changed-what-matters-whats-next/ · https://tech-insider.org/gemma-4-vs-phi-4-mini-vs-qwen3-5-2026/
