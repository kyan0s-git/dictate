# Changelog

All notable changes to Dictate. Generated from conventional commits by scripts/bump-version.mjs.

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
