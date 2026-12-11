// swift-tools-version:5.10
import PackageDescription

let package = Package(
    name: "DeckKit",
    platforms: [.iOS(.v17), .macOS(.v14)],
    products: [
        .library(name: "DeckKit", targets: ["DeckKit"])
    ],
    targets: [
        .target(name: "DeckKit"),
        .testTarget(name: "DeckKitTests", dependencies: ["DeckKit"], exclude: ["test_server.py"]),
    ]
)
