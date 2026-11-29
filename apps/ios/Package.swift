// swift-tools-version: 6.0
// Tamma native iOS/iPadOS companion. `swift build && swift test` runs on macOS; the same
// targets compile for iOS 18+ (`xcodebuild -scheme TammaCompanion-Package -destination
// 'generic/platform=iOS'`) and `xcodegen generate` produces the app project (project.yml).
import PackageDescription

let package = Package(
    name: "TammaCompanion",
    defaultLocalization: "en",
    platforms: [.iOS(.v18), .macOS(.v15)],
    products: [
        .library(name: "TammaCore", targets: ["TammaCore"]),
        .library(name: "TammaUI", targets: ["TammaUI"]),
        .executable(name: "TammaApp", targets: ["TammaApp"]),
    ],
    targets: [
        .target(
            name: "TammaCore",
            swiftSettings: [.swiftLanguageMode(.v6)]
        ),
        .target(
            name: "TammaUI",
            dependencies: ["TammaCore"],
            resources: [.process("Resources")],
            swiftSettings: [.swiftLanguageMode(.v6)]
        ),
        .executableTarget(
            name: "TammaApp",
            dependencies: ["TammaCore", "TammaUI"],
            swiftSettings: [.swiftLanguageMode(.v6)]
        ),
        .testTarget(
            name: "TammaTests",
            dependencies: ["TammaCore", "TammaUI"],
            swiftSettings: [.swiftLanguageMode(.v6)]
        ),
    ]
)
