// swift-tools-version: 6.0
// dictate-ane: runs Parakeet TDT 0.6B v3 (Core ML) on the Apple Neural
// Engine for Dictate's worker. Apple Silicon, macOS 14+ only; built by
// scripts/build-sidecars.mjs for aarch64-apple-darwin.
import PackageDescription

let package = Package(
    name: "dictate-ane",
    platforms: [.macOS(.v14)],
    products: [
        .executable(name: "dictate-ane", targets: ["dictate-ane"])
    ],
    dependencies: [
        // Apache-2.0. Pinned: the helper is checked against the ONNX path
        // (scripts/mac-check.sh) before the pin moves.
        .package(url: "https://github.com/FluidInference/FluidAudio.git", exact: "0.18.6")
    ],
    targets: [
        // Framing only (Foundation): unit-tested without models.
        .target(name: "AneProtocol"),
        .executableTarget(
            name: "dictate-ane",
            dependencies: [
                "AneProtocol",
                .product(name: "FluidAudio", package: "FluidAudio"),
            ]
        ),
        .testTarget(name: "AneProtocolTests", dependencies: ["AneProtocol"]),
    ],
    // FluidAudio's types predate strict Sendable checking in places.
    swiftLanguageModes: [.v5]
)
