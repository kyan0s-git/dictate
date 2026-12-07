#!/usr/bin/env python3
"""Add classroom cases to an eval set: a teacher far from the laptop,
classmates talking next to it, and recordings made at a weak input level.

    python3 -I make_classroom.py <dir with test.clean.parquet, test.other.parquet> <sets dir> [--seed 23]

Built from LibriSpeech (CC-BY-4.0), like make_sets.py. Per case it writes:
  <case>.wav          16 kHz mono
  <case>.txt          every reference word (teacher and classmates), by start time
  <case>.teacher.txt  the teacher's words only
  <case>.turns.json   reference turns (teacher = speaker 0), trimmed to speech
  <case>.roles.json   {"teacher": 0}
and appends the cases to manifest.json (kind "classroom").

How the room is simulated:
- The teacher is several metres away: their speech is convolved with a
  synthetic room impulse response (exponential decay, RT60 about 0.7 s, the
  direct sound 4 dB below the reverberation) and sits about 8 dB below the
  classmates.
- Classmates are next to the microphone: dry speech, short utterances
  (under 5 s), about half of them over the teacher's speech and half in
  the teacher's pauses.
- Room noise: a constant low-passed noise floor.
- "weak" cases scale everything down by 22 dB and add microphone self-noise,
  as a laptop with a low input gain would record.

Cases:
  classroom-near        teacher far + two near classmates, normal level
  classroom-near-weak   the same room recorded weakly
  lecture-far           teacher far, no classmates, normal level
  lecture-far-weak      teacher far, no classmates, weak
  classroom-walking     the teacher walks over to the laptop for the middle
                        third: dry and as loud as the classmates there
  classroom-group       group work: one classmate at the table talks more
                        than the teacher
"""
import io, json, random, sys
from pathlib import Path

import numpy as np
import pyarrow.parquet as pq
import soundfile as sf

SR = 16_000


def load(path):
    t = pq.read_table(path, columns=["audio", "text", "speaker_id", "chapter_id", "id"]).to_pylist()
    chapters = {}
    for r in t:
        chapters.setdefault((r["speaker_id"], r["chapter_id"]), []).append(r)
    for v in chapters.values():
        v.sort(key=lambda r: r["id"])
    return chapters


def pcm(row):
    a, sr = sf.read(io.BytesIO(row["audio"]["bytes"]), dtype="float32")
    assert sr == SR, sr
    return a.astype(np.float64)


def speech_bounds(a, floor_db=-35.0):
    f = SR // 50
    n = len(a) // f
    if n == 0:
        return 0, len(a)
    rms = np.sqrt(np.mean(a[: n * f].reshape(n, f) ** 2, axis=1))
    loud = np.nonzero(rms > rms.max() * 10 ** (floor_db / 20))[0]
    return loud[0] * f, (loud[-1] + 1) * f


def rms_db(a):
    return 20 * np.log10(np.sqrt(np.mean(a ** 2)) + 1e-12)


def set_level(a, db):
    return a * 10 ** ((db - rms_db(a)) / 20)


def room_ir(rng, rt60=0.7, drr_db=-4.0):
    n = int(rt60 * SR)
    t = np.arange(n) / SR
    tail = rng.standard_normal(n) * np.exp(-6.9 * t / rt60)
    tail[: int(0.003 * SR)] = 0  # first reflections arrive after the direct sound
    tail /= np.sqrt(np.sum(tail ** 2))
    ir = tail * 10 ** (-drr_db / 20)
    ir[0] += 1.0
    return ir


def convolve(a, ir):
    n = len(a) + len(ir) - 1
    size = 1 << (n - 1).bit_length()
    y = np.fft.irfft(np.fft.rfft(a, size) * np.fft.rfft(ir, size), size)[:n]
    return y[: len(a)]


def lowpass_noise(rng, n, alpha=0.97):
    w = rng.standard_normal(n)
    y = np.empty(n)
    acc = 0.0
    for i in range(0, n, 1):
        acc = alpha * acc + (1 - alpha) * w[i]
        y[i] = acc
    return y


def build(nprng, rng, clean, teacher_key, classmates, max_sec, with_classmates, walk=False):
    """Returns (audio, all_items, turns) where items are (start_s, speaker, text).
    With `walk`, the teacher's utterances in the middle third are spoken
    next to the microphone (dry, classmates' level)."""
    # Teacher: one chapter read as a lecture, 0.5-1.2 s pauses.
    t_parts, items, turns, pos = [], [], [], 0
    pauses = []
    for row in clean[teacher_key]:
        a = pcm(row)
        if pos + len(a) > max_sec * SR and t_parts:
            break
        s, e = speech_bounds(a)
        items.append((pos / SR, 0, row["text"]))
        turns.append((pos + s, pos + e, 0))
        t_parts.append(a)
        pos += len(a)
        gap = int(rng.uniform(0.5, 1.2) * SR)
        pauses.append(pos)
        t_parts.append(np.zeros(gap))
        pos += gap
    teacher = np.concatenate(t_parts)
    # Which samples the teacher speaks near the laptop (middle third).
    near_mask = np.zeros(len(teacher), dtype=bool)
    if walk:
        near_mask[len(teacher) // 3 : 2 * len(teacher) // 3] = True
    # Make room for side talk in some pauses: widen them by the utterance.
    side = []
    if with_classmates:
        for k, (spk, rows) in enumerate(classmates):
            for row in rows:
                side.append((k + 1, row))
        rng.shuffle(side)
    total = len(teacher)
    # Positions: half over teacher speech, half in pauses (pause widened).
    placed = []
    for j, (spk, row) in enumerate(side):
        a = pcm(row)
        if j % 2 == 0:
            at = int(rng.uniform(0.05, 0.9) * total)
            placed.append((at, spk, row, a, False))
        else:
            p = pauses[int(rng.uniform(0.05, 0.95) * len(pauses))]
            placed.append((p, spk, row, a, True))
    # Insert widened pauses from the end so earlier positions stay valid.
    shift_events = sorted([(p[0], len(p[3]) + int(0.3 * SR)) for p in placed if p[4]], key=lambda x: -x[0])
    for at, extra in shift_events:
        teacher = np.concatenate([teacher[:at], np.zeros(extra), teacher[at:]])
        near_mask = np.concatenate([near_mask[:at], np.zeros(extra, dtype=bool), near_mask[at:]])
        items = [(t + (extra / SR if t * SR >= at else 0), s, x) for t, s, x in items]
        turns = [(a + (extra if a >= at else 0), b + (extra if a >= at else 0), s) for a, b, s in turns]
        placed = [(q[0] + (extra if q[0] > at else 0),) + q[1:] for q in placed]
    room = convolve(np.where(near_mask, 0.0, teacher), room_ir(nprng))
    room = set_level(room, -30.0) if np.any(room) else room
    if near_mask.any():
        # Near the laptop: little reverberation, at the classmates' level.
        close = convolve(np.where(near_mask, teacher, 0.0), room_ir(nprng, rt60=0.4, drr_db=8.0))
        room = room + set_level(close, -22.0)
    near = np.zeros(len(room) + 6 * SR)
    for at, spk, row, a, in_pause in placed:
        at = at + (int(0.15 * SR) if in_pause else 0)
        a = set_level(a, -22.0 + rng.uniform(-3, 2))
        end = min(len(near), at + len(a))
        near[at:end] += a[: end - at]
        s, e = speech_bounds(a)
        items.append((at / SR, spk, row["text"]))
        turns.append((at + s, at + e, spk))
    mix = np.zeros(len(near))
    mix[: len(room)] += room
    mix += near
    last = max(b for _, b, _ in turns)
    mix = mix[: last + SR]
    noise = lowpass_noise(nprng, len(mix))
    mix += set_level(noise, -55.0)
    return mix, items, turns


def main():
    src, out = Path(sys.argv[1]), Path(sys.argv[2])
    seed = int(sys.argv[sys.argv.index("--seed") + 1]) if "--seed" in sys.argv else 23
    rng, nprng = random.Random(seed), np.random.default_rng(seed)
    clean = load(src / "test.clean.parquet")
    manifest_path = out / "manifest.json"
    manifest = json.loads(manifest_path.read_text())
    manifest["cases"] = [c for c in manifest["cases"] if c.get("kind") != "classroom"]

    by_spk = {}
    for (spk, ch), rows in clean.items():
        by_spk.setdefault(spk, []).extend(rows)
    long_chapters = sorted(k for k, v in clean.items() if len(v) >= 12)
    keys = rng.sample(long_chapters, 2)
    teachers = {k[0] for k in keys}
    short = {s: [r for r in rows if len(r["audio"]["bytes"]) < 5 * SR * 2 + 1000] for s, rows in by_spk.items() if s not in teachers}
    pool = sorted(s for s, rows in short.items() if len(rows) >= 4)

    def save(name, audio, items, turns, note, weak):
        if weak:
            audio = audio * 10 ** (-22 / 20) + nprng.standard_normal(len(audio)) * 10 ** (-72 / 20)
        peak = np.abs(audio).max()
        if peak > 0.99:
            audio = audio * 0.99 / peak
        sf.write(out / f"{name}.wav", audio.astype(np.float32), SR, subtype="PCM_16")
        items = sorted(items)
        (out / f"{name}.txt").write_text(" ".join(t for _, _, t in items) + "\n")
        (out / f"{name}.teacher.txt").write_text(" ".join(t for _, s, t in items if s == 0) + "\n")
        js = [{"start_ms": int(a * 1000 / SR), "end_ms": int(b * 1000 / SR), "speaker": s, "confidence": 1.0} for a, b, s in sorted(turns)]
        (out / f"{name}.turns.json").write_text(json.dumps(js))
        (out / f"{name}.roles.json").write_text(json.dumps({"teacher": 0}))
        manifest["cases"].append({"case": name, "audio": f"{name}.wav", "kind": "classroom", "seconds": round(len(audio) / SR, 1),
                                  "speakers": len({s for _, _, s in turns}), "note": note})
        print(f"{name:24} {len(audio)/SR:6.1f}s  speech {rms_db(audio):6.1f} dBFS  {note}")

    mates = [(s, rng.sample(short[s], 4)) for s in rng.sample(pool, 2)]
    a, items, turns = build(nprng, rng, clean, keys[0], mates, 240, True)
    note = f"teacher {keys[0][0]} far (reverb), classmates {[m[0] for m in mates]} near"
    save("classroom-near", a, items, turns, note, False)
    save("classroom-near-weak", a, items, turns, note + ", recorded 22 dB weaker", True)
    a, items, turns = build(nprng, rng, clean, keys[1], [], 200, False)
    note = f"teacher {keys[1][0]} far (reverb), alone"
    save("lecture-far", a, items, turns, note, False)
    save("lecture-far-weak", a, items, turns, note + ", recorded 22 dB weaker", True)
    # Added later; generated last so the cases above stay the same.
    a, items, turns = build(nprng, rng, clean, keys[0], mates, 240, True, walk=True)
    note = f"teacher {keys[0][0]} walks to the laptop for the middle third, classmates {[m[0] for m in mates]} near"
    save("classroom-walking", a, items, turns, note, False)
    chatty = sorted(s for s, rows in short.items() if len(rows) >= 20 and s not in {m[0] for m in mates})
    talker = rng.choice(chatty)
    group = [(talker, rng.sample(short[talker], 20)), mates[1]]
    a, items, turns = build(nprng, rng, clean, keys[1], group, 60, True)
    note = f"group work: teacher {keys[1][0]} far, classmate {talker} talks more than the teacher, {mates[1][0]} near"
    save("classroom-group", a, items, turns, note, False)
    manifest_path.write_text(json.dumps(manifest, indent=2))


if __name__ == "__main__":
    main()
