# Changelog

All notable changes to Dictate. Generated from conventional commits by scripts/bump-version.mjs.

## Unreleased

### Features

- **Pause processing.** A Pause button (recording page, sidebar, Cmd/Ctrl+Shift+P) holds processing mid-step with the models loaded and nothing lost; Resume carries on from the same place. Pausing covers all recordings and is remembered after a restart.
- **Speaker priorities, for any recording.** Click a speaker on the recording page to rename them or set how much they count in the notes:
  - *Main speaker*: the notes centre on them, and other people's short side remarks are left out (their questions, answers and longer contributions stay in). Works with any template; the Lecture or talk template still picks the person who talks most automatically.
  - *Leave out of notes*: everything they say stays in the transcript, dimmed, but never reaches the notes. For a TV, a conversation at the next table, or a voice assistant.
  - Choices are kept when the recording is processed again, including recordings of your mic plus system audio.
- Neutral speaker names: the main speaker is called "Main speaker" (not "Teacher"), and nobody is called "Classmate". Roles saved by 0.3.0 load as the main speaker.
- Shorter text on the recording page; explanations moved into tooltips. The Lecture template is now "Lecture or talk".
- Settings → Vocabulary now says that the list belongs to the workspace it names, and that each workspace has its own.

### Fixes

- "Process later" on a recording that is being processed now stops it at once. It used to wait for the current step to end, which for a long recording's transcription could take many minutes, so the button seemed to do nothing. Finished steps and transcription progress (saved every chunk) are kept.
- Force quitting Dictate, or it crashing, no longer leaves processing running in the background: the worker and the notes model stop within seconds, and the recording is finished from where it was at the next launch. Half-written temporary files left by a kill are cleaned up at launch.
- Selecting recordings and choosing "Process later" now says how many were set aside.

## 0.3.0

### Features

- **Battery-aware processing.**
  - Settings → Power picks what happens on battery: process efficiently (default), use only the low-power cores, or wait until the computer is plugged in. Plugged in, processing always runs at full speed.
  - A recording can be set aside with "Process later" and started any time with "Process now". Waiting recordings show why they wait.
  - Processing pauses and resumes at the end of a step (finding speakers, transcription, alignment, notes, storage) without redoing finished steps.
  - Each recording shows how long processing took, the CPU time it used, and whether transcription ran on the Neural Engine or the CPU.
  - Processing uses the performance cores (at most 8) instead of every core, and the low-power profile runs at background priority (`taskpolicy -b` on macOS).
- **Neural Engine transcription on Apple Silicon.** A Swift helper runs Parakeet through Core ML (FluidAudio) on the Neural Engine, and the CPU takes over if it fails. Install `parakeet-tdt-0.6b-v3-coreml` in Settings → Models. `scripts/mac-check.sh` measures it against the CPU path; it has not yet been run on a Mac.
- **Cleaner playback.** Each recording gets a cleaned-up listening copy: rumble removed, typing, fans and room noise reduced by the GTCRN denoiser, quiet or far-away speakers brought up to an even level and sudden loud sounds limited. The player has a "Clean up audio" switch; transcription always uses the original.
- **Fewer wrong words.**
  - Vocabulary acronyms are fixed whatever the recogniser's confidence: "IEA" becomes IAEA, "I A E A" and "i. a. e. a." are joined, and capitalisation is applied ("iphone" → iPhone).
  - "Correct a word" replaces a word or phrase throughout a recording's transcript and notes, and can add it to the workspace vocabulary for later recordings.
  - Optional removal of filler words (um, uh, erm), keeping punctuation and capitals intact.
  - Tell Dictate how many people speak when it guessed wrong; speakers are found again.
- **Library management.** Rename and retype workspaces, delete them (moving their recordings to another workspace or deleting them), move a recording between workspaces (its retention follows), and select several recordings to move, set aside or delete.
- **Sync to a notes folder.** Choose a folder (an Obsidian vault, a Logseq graph, a notes repository) and every finished recording is kept there as a Markdown note with front matter, in a folder per workspace. Notes follow renames, tags, corrections and moves. When the folder is a Git repository, Dictate commits only its own files, and can push.
- **Keyboard shortcuts.** Cmd/Ctrl+Shift+R starts or stops a recording from any app. In the app: new recording, search, import, library, settings, switching workspaces, pause, bookmark, stop, play, skip. Press ? for the list.
- **More settings.** Default notes template, text size, a cap on processing threads, whether to process recordings as soon as they stop, and whether to make the listening copy.

### Fixes

- The "Compact" audio quality setting was ignored and recordings were stored at Standard quality.

### Known limitations

- The Neural Engine helper and the macOS power readings have not been run on a Mac yet; run `scripts/mac-check.sh`.
- In-app energy figures are CPU time, not watts; `scripts/mac-check.sh` samples chip power with `powermetrics`.
- Processing pauses only between steps, so a long transcription step finishes before a pause takes effect.
- Notes synced to a folder are not encrypted, and deleting a recording does not delete its synced note.

## 0.2.0

### Features

- **Weak audio.**
  - Quiet recordings (a far-away teacher, a low input gain) are levelled before transcription and speaker detection: up to +30 dB, with peaks limited. The saved audio is unchanged.
  - Live captions follow the room's noise floor instead of a fixed threshold, so a quiet speaker is captioned too.
  - A lecture recorded 22 dB too quietly went from 18.6 % to 8.0 % WER.
- **Teacher vs classmates.**
  - With the Lecture template, the teacher and the classmates near the computer are told apart and named "Teacher" / "Classmate N" (renaming still works).
  - A far-away teacher split into two speakers is merged back. The merge now compares voices, not loudness, so a teacher who walks over to the class is no longer mistaken for a classmate (or a classmate for the teacher).
  - Classmates the speaker detection lumps in with the teacher are now found: each teacher turn is scanned for stretches that are louder than the teacher and sound like a different voice. In the synthetic classrooms the share of classmate speech kept out of the teacher's words went from 71 % to 88–100 %.
  - Side talk vs contributions: a classmate's short remark is dimmed and left out of the notes. A question, an answer to the teacher's question, or anything 10 s or longer (a presentation, a long answer) is kept as content.
  - **Teacher selector.** If the wrong person is picked as the teacher (for example in group work, where a student near the laptop talks most), choose the right one on the session page; names, dimming and notes follow.
- **Pause and resume.** The recorder has explicit Pause and Resume buttons next to Start and Stop, plus one in the sidebar while recording. The paused state is shown at once, and the meters and clock dim.
- **Redesigned interface.**
  - Fraunces for titles and headings, Instrument Sans for the interface, and Source Serif 4 for transcripts, notes and live captions. The fonts ship with the app, so nothing is downloaded.
  - Light and dark modes, plus a setting to follow the system. Switch from the sidebar or Settings → General.
  - Line icons instead of text symbols, spacing on a 4 px grid, aligned speaker, teacher, bookmark and tag rows, and keyboard hints on the recording controls.
  - Plain wording: processing steps and model roles are named ("finding speakers", "Transcription") instead of internal ids, plurals are correct, and the language is shown by name.
- The eval has classroom cases (far teacher, near classmates, weak variants) with teacher and role metrics.

### Fixes

- Numbers are no longer glued to the word before them ("a50%", "late90s"): the recognizer writes a number as a separate word marker followed by the digits, and that marker was being dropped. Recordings made before this fix keep the glued words until they are transcribed again.
- The level meters are labelled with the sources actually being recorded; a recording of computer audio only was labelled "Mic".
- The sidebar no longer pulses while recording, and shows Paused in amber instead of red.
- Pausing now ends the live caption in progress instead of leaving it hanging until speech resumes.
- Removed unused dependencies.
- Deleting a session also deletes its per-session settings (note template choice, speaker roles).

### Known limitations

- Teacher/classmate labelling is measured on synthetic classrooms only.
- In group work, the student nearest the laptop usually talks most and is picked as the teacher. Nothing is lost (long stretches stay in the notes), and the Teacher selector fixes the labels.
- A classmate speaking at the teacher's level (not nearer the laptop) is not caught inside the teacher's turns.
- Everything in 0.1.0's list still applies.

## 0.1.0 (2026-12-07)

First release. Everything runs on this computer; see `docs/BENCHMARKS.md` for measured accuracy and `README.md` for what is and is not tested.

### Features

- Recording from the microphone and system audio (Windows, Linux; macOS 14.6 and later), with live captions and a crash-safe encrypted spool. On macOS below 14.6 the system-audio option is disabled and the microphone still records.
- Import of audio and video files.
- Final pass: voice activity detection, Parakeet (tiers B/C) or Moonshine (tier A) transcription, speaker diarization with second-stage re-clustering, word alignment.
- Notes from a local LLM (Qwen3 via llama.cpp in a separate process), with every item checked against the transcript it cites.
- Encrypted library (SQLCipher, per-session keys), search, tags, speaker rename, export to Markdown, TXT, SRT, VTT and JSON with redaction.
- Model manager with resumable, SHA-256-verified downloads, including models packaged in archives.
- Hardware tiers calibrated from measured speed.
- Optional, experimental overlapped-speech pass (install `voxlock-int8`).

### Known limitations

- Not yet tested on physical audio hardware or on a Mac with real audio.
- Overlapped speech on real meetings and heavy background babble still lose words (AMI WER 22–35 %).
- Installers are unsigned unless the signing secrets are configured (`docs/RELEASING.md`).
