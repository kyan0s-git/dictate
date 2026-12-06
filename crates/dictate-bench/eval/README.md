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

The JSON report has, for each case:
- `wer` and `wer_stats`;
- `der` (no collar), `der_collar_250ms` and `der_diarizer` (the diarizer's own turns, before words are assigned to speakers);
- the speaker count;
- per-stage timings, the real-time factor and the generated notes.

## Caveats

- The reference speaker turns cover whole LibriSpeech utterances, including the short silences at their edges. DER without a collar counts those silences as missed speech, so compare `der_collar_250ms` across versions.
- These are read audiobooks spliced into turns, not real meetings: there is no crosstalk realism, no room acoustics and no far-field microphones. Use the numbers to compare versions of Dictate, not to compare against other systems.
