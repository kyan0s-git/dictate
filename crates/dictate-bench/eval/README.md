# End-to-end evaluation

Scores the real product path on public speech. Each file is imported (decoded,
resampled and written to the encrypted spool), finalised by the
`dictate-worker` sidecar (VAD, diarization, ASR, alignment, LLM notes,
transcode), and then compared with the reference transcript and speaker turns.

## 1. Build the test sets

The source is LibriSpeech test-clean and test-other (CC-BY-4.0). Download the two parquet shards into a folder:

```bash
mkdir -p eval/data && cd eval/data
```

```bash
curl -LO https://huggingface.co/datasets/openslr/librispeech_asr/resolve/main/all/test.clean/0000.parquet && mv 0000.parquet test.clean.parquet
```

```bash
curl -LO https://huggingface.co/datasets/openslr/librispeech_asr/resolve/main/all/test.other/0000.parquet && mv 0000.parquet test.other.parquet
```

Then build the sets. This needs `pyarrow`, `numpy`, `soundfile` and `ffmpeg`:

```bash
python3 -I crates/dictate-bench/eval/make_sets.py eval/data eval/sets --seed 7
```

That makes 13 cases (about 33 minutes of audio), chosen at random with a fixed seed:

| Kind | Cases | Measures |
|---|---|---|
| lecture | 3 clean and 2 "other" (harder) chapters, 2–4 min each | WER on long single-speaker audio |
| meeting | 2, 3 and 4 different speakers taking turns, about 3 min each | WER, DER, speaker count |
| meeting-hard | 2 speakers from test-other; 2 speakers with overlapping turns; 3 speakers with 4-voice babble at 10 dB SNR | robustness |
| format | the same 2-speaker meeting as 48 kHz stereo FLAC and as 44.1 kHz stereo 96 kbps MP3 | the import decoders |

### Real meetings (AMI)

`make_ami.py` adds the first 10 minutes of three AMI test meetings
(ES2004a, IS1009a, TS3003a; CC-BY-4.0, four speakers each, headset mix).
They have real crosstalk, backchannels and disfluent speech. The script's
docstring lists the three downloads it needs (audio, BUT "only_words"
RTTMs, manual word annotations):

```bash
python3 -I crates/dictate-bench/eval/make_ami.py eval/ami eval/sets
```

## 2. Run

```bash
node scripts/build-sidecars.mjs
```

```bash
cargo build --release -p dictate-service --example eval
```

```bash
target/release/examples/eval --worker target/<triple>/release --models <models dir> --sets eval/sets --tier A --out tierA.json
```

`--install parakeet-tdt-0.6b-v3-int8,...` first downloads models with the app's installer. `--cases a,b` runs a subset.

### Recording instead of importing (Linux)

`record-linux.sh` plays each case in real time into a private PulseAudio
null sink and records the sink's monitor with the app's own capture loop
(cpal → ALSA → PulseAudio), so the spool, resampling and live path are
the ones a real recording uses. It needs `pulseaudio`, `pulseaudio-utils`
and `libasound2-plugins`, and an eval build with `--features capture`:

```bash
cargo build --release -p dictate-service --example eval --features capture
```

```bash
crates/dictate-bench/eval/record-linux.sh --worker target/<triple>/release --models <models dir> --sets eval/sets --cases meeting-2spk --out rec.json
```

The JSON report has, for each case:
- `wer` and `wer_stats`;
- `der` (no collar), `der_collar_250ms` and `der_diarizer` (the diarizer's own turns, before words are assigned to speakers);
- the speaker count;
- per-stage timings, the real-time factor and the generated notes.

## Scoring

- WER ignores case, punctuation and the filler words *uh, um, hmm, mm, mhm, ah, er, erm, eh* (`dictate-bench/src/wer.rs`). AMI transcribes fillers and LibriSpeech has none; an ASR that drops them is not wrong.
- Reference speaker turns are trimmed to speech (−35 dB floor relative to the utterance's peak), so leading and trailing silence in a LibriSpeech utterance does not count as missed speech.

## Caveats

- Apart from AMI, the meetings are read audiobooks spliced into turns: no room acoustics, no far-field microphones. Use those numbers to compare versions of Dictate, not to compare against other systems.
- AMI's references interleave overlapping speakers' words by start time, which adds a little WER the system cannot avoid.
