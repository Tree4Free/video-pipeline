// swift-tools-version:5.9
import PackageDescription

// The manifest is Swift, so `#if os(macOS)` is legal here: the SwiftUI app target is only
// declared on macOS, while the Foundation-only core module and its tests also build on Linux.
var targets: [Target] = [
    .target(name: "HashWorkerCore"),
    .testTarget(
        name: "HashWorkerCoreTests",
        dependencies: ["HashWorkerCore"],
        resources: [.copy("Fixtures")]
    ),
]
var products: [Product] = [
    .library(name: "HashWorkerCore", targets: ["HashWorkerCore"])
]

#if os(macOS)
    targets.append(
        .executableTarget(name: "VPHashWorker", dependencies: ["HashWorkerCore"])
    )
    products.append(.executable(name: "VPHashWorker", targets: ["VPHashWorker"]))
#endif

let package = Package(
    name: "VPHashWorker",
    platforms: [.macOS(.v14)],
    products: products,
    targets: targets
)
