// swift-tools-version: 5.9
import PackageDescription

// SwiftUI executable — bundled into SCO Screen Recorder.app by
// scripts/build-intel.sh (no checked-in .xcodeproj).
let package = Package(
    name: "SCORecorder",
    platforms: [.macOS(.v12_3)],
    targets: [
        .target(
            name: "CScoFFI",
            path: "Sources/CScoFFI",
            publicHeadersPath: "include"
        ),
        .executableTarget(
            name: "SCORecorder",
            dependencies: ["CScoFFI"],
            path: "Sources",
            exclude: ["CScoFFI", "Info.plist"],
            linkerSettings: [
                // Rust static engine, produced by cargo build
                // --target x86_64-apple-darwin (see scripts/).
                .unsafeFlags([
                    "-L", "../../target/x86_64-apple-darwin/release",
                    "-lsco_ffi",
                ])
            ]
        ),
    ]
)
