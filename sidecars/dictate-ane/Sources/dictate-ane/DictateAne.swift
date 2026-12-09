// dictate-ane: Parakeet TDT 0.6B v3 on the Apple Neural Engine, for
// Dictate's worker. Speaks the frame protocol in AneProtocol over
// stdin/stdout; see crates/dictate-asr/src/ane.rs for the other side.
//
// Never downloads anything: FluidAudio's offline mode is on and the model
// is loaded from the directory Dictate's installer verified.

import AneProtocol
import CoreML
import Darwin
import FluidAudio
import Foundation

let modelId = "parakeet-tdt-0.6b-v3-coreml"

@main
struct DictateAne {
    static func main() async {
        // The protocol owns the original stdout; anything else that prints
        // (a library log line) goes to stderr instead of corrupting frames.
        let out = FileHandle(fileDescriptor: dup(STDOUT_FILENO), closeOnDealloc: true)
        dup2(STDERR_FILENO, STDOUT_FILENO)
        var input = FileSource(FileHandle.standardInput)
        ModelHub.offlineMode = true

        var engine: Engine?
        while true {
            let req: Request
            do {
                guard let r = try readRequest(&input) else { return }
                req = r
            } catch {
                // The stream is out of step; nothing more can be read safely.
                send(out, .error("bad request: \(error)"))
                return
            }
            switch req.type {
            case "hello":
                do {
                    let e = try await Engine.load(from: req.modelsDir ?? "")
                    engine = e
                    send(out, .ready(modelId: modelId, computeUnits: "cpuAndNeuralEngine"))
                } catch {
                    send(out, .error("could not load the Core ML model: \(error)"))
                }
            case "transcribe":
                let samples: [Float]
                do {
                    samples = try readSamples(&input, count: req.nSamples ?? 0)
                } catch {
                    send(out, .error("bad audio: \(error)"))
                    return
                }
                guard let e = engine else {
                    send(out, .error("transcribe before hello"))
                    continue
                }
                do {
                    send(out, try await e.transcribe(samples))
                } catch {
                    send(out, .error("transcription failed: \(error)"))
                }
            case "shutdown":
                return
            default:
                send(out, .error("unknown request \(req.type)"))
            }
        }
    }

    static func send(_ out: FileHandle, _ reply: Reply) {
        guard let frame = try? encodeFrame(reply) else { return }
        do {
            try out.write(contentsOf: frame)
        } catch {
            // The worker went away.
            exit(0)
        }
    }
}

final class Engine {
    let manager: AsrManager
    let models: AsrModels
    let vocabulary: [Int: String]

    private init(manager: AsrManager, models: AsrModels, vocabulary: [Int: String]) {
        self.manager = manager
        self.models = models
        self.vocabulary = vocabulary
    }

    static func load(from dir: String) async throws -> Engine {
        let url = URL(fileURLWithPath: dir, isDirectory: true)
        let config = MLModelConfiguration()
        config.computeUnits = .cpuAndNeuralEngine
        let models = try AsrModels.loadLocal(
            from: url, version: .v3, configuration: config, encoderPrecision: .int8,
            encoderComputeUnits: .cpuAndNeuralEngine)
        let manager = AsrManager(config: .default)
        try await manager.loadModels(models)
        let vocab = try parseVocabulary(
            try Data(contentsOf: url.appendingPathComponent("parakeet_vocab.json")))
        return Engine(manager: manager, models: models, vocabulary: vocab)
    }

    func transcribe(_ samples: [Float]) async throws -> Reply {
        let result: ASRResult
        do {
            result = try await run(samples)
        } catch {
            // The manager can drop its models (memory pressure, a reset);
            // load them again once before giving up.
            try await manager.loadModels(models)
            result = try await run(samples)
        }
        let timings = result.tokenTimings ?? []
        let tokens = timings.map { vocabulary[$0.tokenId] ?? $0.token }
        return .result(
            tokens: tokens,
            timestamps: timings.map { Float($0.startTime) },
            text: result.text,
            duration: Float(result.duration))
    }

    private func run(_ samples: [Float]) async throws -> ASRResult {
        var state = TdtDecoderState.make(decoderLayers: await manager.decoderLayerCount)
        return try await manager.transcribe(samples, decoderState: &state, language: nil)
    }
}
