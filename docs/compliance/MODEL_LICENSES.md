# Model licences

Dictate ships no model weights inside its installers. Users download models from the URLs pinned in `models/manifest/models.json`, and each download is checked against its SHA-256. The licence below is the one recorded in the manifest. **A legal review has not been done yet** (spec §15, Phase 0), so treat this as a working list, not advice.

| Model id | Role | Tiers | Licence (manifest) | Downloaded from | Notes |
|---|---|---|---|---|---|
| silero-vad-v5 | voice activity | A/B/C | MIT | k2-fsa/sherpa-onnx releases | |
| parakeet-tdt-0.6b-v3-int8 | final ASR | B/C | **CC-BY-4.0** | Hugging Face mirror `csukuangfj/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8` (an ONNX export of NVIDIA's model) | **Attribution required.** The manifest's `attribution` field names NVIDIA, the source, the licence and the ONNX/int8 conversion, and Settings → About & licences shows it (a test fails if a CC-BY entry lacks one). Confirm that the mirror's terms match NVIDIA's model card. |
| moonshine-base-en-int8 | final ASR | A | MIT | HF `csukuangfj/sherpa-onnx-moonshine-base-en-int8` | |
| moonshine-tiny-en-int8 | live captions | A/B/C | MIT | HF `csukuangfj/sherpa-onnx-moonshine-tiny-en-int8` | |
| pyannote-segmentation-3.0 | speaker segmentation | A/B/C | MIT | HF `csukuangfj/sherpa-onnx-pyannote-segmentation-3-0` | The upstream pyannote model is gated behind a user agreement on Hugging Face; confirm that redistribution through the mirror is allowed. |
| 3dspeaker-campplus-en-voxceleb | speaker embedding | A/B/C | Apache-2.0 | k2-fsa/sherpa-onnx releases (export of 3D-Speaker's `speech_campplus_sv_en_voxceleb_16k`) | Replaced WeSpeaker ResNet34 after the diarization eval (docs/BENCHMARKS.md). Trained on VoxCeleb; check whether the dataset terms carry over to the weights. |
| gtcrn-simple | speech enhancement | A/B/C | MIT | k2-fsa/sherpa-onnx releases | |
| voxlock-int8 | target-speaker extraction (optional overlap pass) | none (user installs it) | Apache-2.0 | k2-fsa/sherpa-onnx `speech-enhancement-models` release, `sherpa-onnx-voxlock-int8.tar.bz2` (the installer unpacks two files from it) | VoxLock by Arbaz Siddiqui, fine-tuned from Ke Zhang's REAL-TSE baseline. The manifest's `attribution` credits both. The Hugging Face upload lacks the ONNX metadata sherpa-onnx needs, so the sherpa export is used. Check the training data's terms (REAL-TSE is trained on real conversations). |
| qwen3-1.7b-q4_k_m | notes LLM | A/B | Apache-2.0 | HF `unsloth/Qwen3-1.7B-GGUF` | Third-party quantisation of Qwen3. |
| qwen3-4b-q4_k_m | notes LLM | C | Apache-2.0 | HF `Qwen/Qwen3-4B-GGUF` | |

## Runtime libraries with their own notices

- sherpa-onnx (Apache-2.0) with statically linked ONNX Runtime (MIT), in `dictate-worker` and the app.
- llama.cpp (MIT), in `dictate-llm-host`.
- SQLCipher (BSD-style) with vendored OpenSSL (Apache-2.0), in the app and the worker.

The release workflow attaches CycloneDX SBOMs that cover every Rust and npm dependency. Generating a third-party notices file from them for the installers is still to do.
