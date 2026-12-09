// Wire format shared with crates/dictate-asr/src/ane.rs: each frame is a
// little-endian UInt32 header length, a JSON header, and, after a
// `transcribe` request, `n_samples` little-endian Float32 samples.

import Foundation

public enum FrameError: Error, Equatable {
    case truncated
    case headerTooLarge(UInt32)
    case badHeader(String)
}

/// Where frames are read from (stdin, or a buffer in tests).
public protocol ByteSource {
    /// Exactly `count` bytes, `nil` at a clean end of stream before any byte.
    mutating func read(exactly count: Int) throws -> Data?
}

public struct FileSource: ByteSource {
    let handle: FileHandle
    public init(_ handle: FileHandle) { self.handle = handle }

    public mutating func read(exactly count: Int) throws -> Data? {
        var out = Data()
        out.reserveCapacity(count)
        while out.count < count {
            guard let chunk = try handle.read(upToCount: count - out.count), !chunk.isEmpty else {
                if out.isEmpty { return nil }
                throw FrameError.truncated
            }
            out.append(chunk)
        }
        return out
    }
}

public struct DataSource: ByteSource {
    var data: Data
    public init(_ data: Data) { self.data = data }

    public mutating func read(exactly count: Int) throws -> Data? {
        if data.isEmpty && count > 0 { return nil }
        guard data.count >= count else { throw FrameError.truncated }
        let out = data.prefix(count)
        data = data.dropFirst(count)
        return Data(out)
    }
}

public struct Request: Codable, Equatable {
    public var type: String
    public var modelsDir: String?
    public var offsetMs: UInt64?
    public var nSamples: Int?

    enum CodingKeys: String, CodingKey {
        case type
        case modelsDir = "models_dir"
        case offsetMs = "offset_ms"
        case nSamples = "n_samples"
    }

    public init(type: String, modelsDir: String? = nil, offsetMs: UInt64? = nil, nSamples: Int? = nil) {
        self.type = type
        self.modelsDir = modelsDir
        self.offsetMs = offsetMs
        self.nSamples = nSamples
    }
}

public enum Reply: Equatable {
    case ready(modelId: String, computeUnits: String)
    case result(tokens: [String], timestamps: [Float], text: String, duration: Float)
    case error(String)

    func json() throws -> Data {
        let obj: [String: Any]
        switch self {
        case .ready(let id, let units):
            obj = ["type": "ready", "model_id": id, "compute_units": units]
        case .result(let tokens, let ts, let text, let duration):
            obj = [
                "type": "result", "tokens": tokens, "timestamps": ts.map { Double($0) },
                "text": text, "duration": Double(duration),
            ]
        case .error(let message):
            obj = ["type": "error", "message": message]
        }
        return try JSONSerialization.data(withJSONObject: obj, options: [.sortedKeys])
    }
}

/// Largest header accepted (a request header is a few dozen bytes).
public let maxHeader: UInt32 = 1 << 20
/// Largest request: one hour of 16 kHz audio per chunk is far beyond use.
public let maxSamples = 16_000 * 3_600

public func readRequest<S: ByteSource>(_ src: inout S) throws -> Request? {
    guard let lenBytes = try src.read(exactly: 4) else { return nil }
    let len = lenBytes.withUnsafeBytes { UInt32(littleEndian: $0.loadUnaligned(as: UInt32.self)) }
    guard len <= maxHeader else { throw FrameError.headerTooLarge(len) }
    guard let body = try src.read(exactly: Int(len)) else { throw FrameError.truncated }
    do {
        return try JSONDecoder().decode(Request.self, from: body)
    } catch {
        throw FrameError.badHeader(String(describing: error))
    }
}

public func readSamples<S: ByteSource>(_ src: inout S, count: Int) throws -> [Float] {
    guard count >= 0, count <= maxSamples else { throw FrameError.badHeader("n_samples \(count)") }
    if count == 0 { return [] }
    guard let bytes = try src.read(exactly: count * 4) else { throw FrameError.truncated }
    return bytes.withUnsafeBytes { raw in
        (0..<count).map { i in
            Float(bitPattern: UInt32(littleEndian: raw.loadUnaligned(fromByteOffset: i * 4, as: UInt32.self)))
        }
    }
}

public func encodeFrame(_ reply: Reply) throws -> Data {
    let body = try reply.json()
    var len = UInt32(body.count).littleEndian
    var out = Data(bytes: &len, count: 4)
    out.append(body)
    return out
}

/// Request frame (tests, and the shape the worker sends).
public func encodeRequest(_ req: Request, samples: [Float] = []) throws -> Data {
    let body = try JSONEncoder().encode(req)
    var len = UInt32(body.count).littleEndian
    var out = Data(bytes: &len, count: 4)
    out.append(body)
    for s in samples {
        var bits = s.bitPattern.littleEndian
        out.append(Data(bytes: &bits, count: 4))
    }
    return out
}

/// Parakeet's vocabulary file (`{"0": "<unk>", …}`) as id → raw piece, so
/// tokens go back to the worker with their `▁` word markers intact.
public func parseVocabulary(_ data: Data) throws -> [Int: String] {
    guard let obj = try JSONSerialization.jsonObject(with: data) as? [String: String] else {
        throw FrameError.badHeader("vocabulary is not a string map")
    }
    var out: [Int: String] = [:]
    for (k, v) in obj {
        if let id = Int(k) { out[id] = v }
    }
    return out
}
