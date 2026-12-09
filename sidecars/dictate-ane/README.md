# dictate-ane

A small helper that runs Parakeet TDT 0.6B v3 (Core ML conversion by
FluidInference, CC-BY-4.0) on the Apple Neural Engine through
[FluidAudio](https://github.com/FluidInference/FluidAudio) (Apache-2.0).
Dictate's worker starts it for the final transcription pass on Apple Silicon
and talks to it over stdin/stdout (see `crates/dictate-asr/src/ane.rs`).
It never downloads models: Dictate's installer fetches and verifies them.

```bash
swift build -c release   # built by scripts/build-sidecars.mjs on aarch64-apple-darwin
swift test               # frame protocol tests (no models needed)
```
