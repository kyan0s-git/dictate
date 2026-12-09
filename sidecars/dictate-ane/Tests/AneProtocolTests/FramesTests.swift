import XCTest
@testable import AneProtocol

final class FramesTests: XCTestCase {
    func testRequestWithSamplesRoundTrips() throws {
        let req = Request(type: "transcribe", offsetMs: 1500, nSamples: 3)
        var src = DataSource(try encodeRequest(req, samples: [0.5, -0.25, 1]))
        XCTAssertEqual(try readRequest(&src), req)
        XCTAssertEqual(try readSamples(&src, count: 3), [0.5, -0.25, 1])
        XCTAssertNil(try readRequest(&src))
    }

    func testTruncatedAndOversizedFramesAreErrors() throws {
        let full = try encodeRequest(Request(type: "hello", modelsDir: "/m"))
        var cut = DataSource(full.prefix(full.count - 2))
        XCTAssertThrowsError(try readRequest(&cut))

        var huge = UInt32(maxHeader + 1).littleEndian
        var big = DataSource(Data(bytes: &huge, count: 4))
        XCTAssertThrowsError(try readRequest(&big))

        var badJSON = DataSource({ () -> Data in
            var n = UInt32(3).littleEndian
            var d = Data(bytes: &n, count: 4)
            d.append("{]x".data(using: .utf8)!)
            return d
        }())
        XCTAssertThrowsError(try readRequest(&badJSON))
        XCTAssertThrowsError(try { var s = DataSource(Data()); _ = try readSamples(&s, count: -1) }())
    }

    func testEmptyInputIsACleanEnd() throws {
        var src = DataSource(Data())
        XCTAssertNil(try readRequest(&src))
    }

    func testRepliesUseTheWorkerFieldNames() throws {
        let frame = try encodeFrame(.result(tokens: ["▁in"], timestamps: [0.25], text: "in", duration: 1))
        let body = frame.dropFirst(4)
        let obj = try JSONSerialization.jsonObject(with: body) as? [String: Any]
        XCTAssertEqual(obj?["type"] as? String, "result")
        XCTAssertEqual(obj?["tokens"] as? [String], ["▁in"])
        XCTAssertEqual(obj?["timestamps"] as? [Double], [0.25])
        let ready = try JSONSerialization.jsonObject(
            with: try encodeFrame(.ready(modelId: "m", computeUnits: "cpuAndNeuralEngine")).dropFirst(4)
        ) as? [String: Any]
        XCTAssertEqual(ready?["model_id"] as? String, "m")
    }

    func testVocabularyKeepsWordMarkers() throws {
        let v = try parseVocabulary(#"{"0": "<unk>", "7863": "▁", "12": "▁the"}"#.data(using: .utf8)!)
        XCTAssertEqual(v[7863], "▁")
        XCTAssertEqual(v[12], "▁the")
    }
}
