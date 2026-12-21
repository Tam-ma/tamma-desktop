// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "TammaUsageWidgetShared",
    platforms: [.macOS(.v14)],
    products: [
        .library(name: "TammaUsageWidgetShared", targets: ["TammaUsageWidgetShared"]),
    ],
    targets: [
        .target(
            name: "TammaUsageWidgetShared",
            path: "Shared"
        ),
        .testTarget(
            name: "TammaUsageWidgetSharedTests",
            dependencies: ["TammaUsageWidgetShared"],
            path: "Tests"
        ),
    ]
)
