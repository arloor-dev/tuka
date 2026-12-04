// swift-tools-version: 5.10
import PackageDescription

let package = Package(
    name: "MacCtl",
    platforms: [
        .macOS(.v14)
    ],
    products: [
        .library(name: "MacCtlCore", targets: ["MacCtlCore"]),
        .executable(name: "mac-ctl", targets: ["MacCtlCLI"]),
    ],
    targets: [
        .target(
            name: "MacCtlCore",
            linkerSettings: [
                .linkedFramework("AppKit"),
                .linkedFramework("ApplicationServices"),
                .linkedFramework("CoreGraphics"),
                .linkedFramework("CoreText"),
                .linkedFramework("QuartzCore"),
                .linkedFramework("ScreenCaptureKit"),
            ]
        ),
        .executableTarget(
            name: "MacCtlCLI",
            dependencies: ["MacCtlCore"]
        ),
        .testTarget(
            name: "MacCtlTests",
            dependencies: ["MacCtlCore"]
        ),
    ]
)
