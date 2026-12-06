# ADR 0001: Run the LLM in its own process

- Status: accepted
- Date: 2026-12-06
- Spec: §3.1 (process model, crash isolation)

## Context

The spec puts the heavy final-pass work in a worker sidecar, separate from the UI process. The first implementation loaded llama.cpp (through `llama-cpp-2`) inside that worker, next to sherpa-onnx with its statically linked, prebuilt ONNX Runtime.

On Linux, a worker or app binary built with both crashed with heap corruption (`munmap_chunk(): invalid pointer`, `std::bad_alloc`) as soon as both libraries were in use. The prebuilt ONNX Runtime and the locally compiled llama.cpp each instantiate libstdc++ templates (for example `std::regex`), compiled by different toolchains. The linker merges these weak symbols into one copy, so one library ends up running the other's incompatible code.

Feature unification makes this easy to trigger by accident. If one `cargo build` turns on `dictate-llm/llama` for any package, every binary in that build is linked with llama.cpp.

## Decision

- llama.cpp runs only in **`dictate-llm-host`**, a small binary whose sole job is to load one GGUF and generate text. The worker talks to it through `dictate_llm::host::SubprocessLlm`, which implements the same `LlmEngine` trait, over stdio. Each message is a little-endian u32 length followed by JSON (`Load`, `Generate`, `Shutdown`; replies `Loaded`, `Text`, `Error`).
- The worker no longer has a `llama` feature. Only `dictate-llm-host` enables `dictate-llm/llama`.
- The two sidecars are built in **separate cargo invocations** (`scripts/build-sidecars.mjs`, CI and the release workflow).

## Consequences

- An LLM crash or out-of-memory failure kills only the host. The worker reports a notes failure, and the transcript is kept.
- Memory is returned to the OS when the host exits. Today the host stays resident for as long as the worker lives; unloading it after notes are done (spec §12.2) is a follow-up.
- Every generation call pays for a JSON round-trip on stdio, which is negligible next to inference time.
- Another binary to sign and ship: `tauri.release.conf.json` lists both sidecars in `externalBin`.
- If the worker cannot find `dictate-llm-host` next to its own executable, notes fall back to the extractive template, as they do when no LLM is installed.
