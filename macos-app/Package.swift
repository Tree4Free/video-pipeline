// swift-tools-version:5.9
import PackageDescription

// The manifest is Swift, so `#if os(macOS)` is legal here: the SwiftUI app target is only
// declared on macOS, while the Foundation-only core module and its tests also build on Linux.
var targets: [Target] = [
    .target(name: "VideoPipelineCore"),
    .testTarget(
        name: "VideoPipelineCoreTests",
        dependencies: ["VideoPipelineCore"]
    ),
]
var products: [Product] = [
    .library(name: "VideoPipelineCore", targets: ["VideoPipelineCore"])
]

#if os(macOS)
    targets.append(
        .executableTarget(name: "VideoPipeline", dependencies: ["VideoPipelineCore"])
    )
    products.append(.executable(name: "VideoPipeline", targets: ["VideoPipeline"]))
#endif

let package = Package(
    name: "VideoPipeline",
    platforms: [.macOS(.v14)],
    products: products,
    targets: targets
)
