// swift-tools-version: 6.1
import PackageDescription

let package = Package(
    name: "TukaPermissions",
    platforms: [.macOS(.v14)],
    products: [
        .library(name: "TukaPermissions", type: .static, targets: ["TukaPermissions"])
    ],
    dependencies: [
        .package(url: "https://github.com/jaywcjlove/PermissionFlow.git", exact: "3.1.0")
    ],
    targets: [
        .target(name: "TukaPermissions", dependencies: ["PermissionFlow"], path: "Sources")
    ]
)
