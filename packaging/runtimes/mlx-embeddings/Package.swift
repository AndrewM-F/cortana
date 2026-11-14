// swift-tools-version: 6.2
import PackageDescription

let package = Package(
    name: "CortanaMLXEmbeddings",
    platforms: [.macOS(.v14)],
    products: [
        .library(name: "MLXEmbeddingRuntime", targets: ["MLXEmbeddingRuntime"]),
        .executable(name: "mlx-embeddings", targets: ["mlx-embeddings"]),
    ],
    dependencies: [
        .package(
            url: "https://github.com/ml-explore/mlx-swift-lm",
            revision: "6352907543270ae9c61fcaf59cb3e07b0b989ea1"
        ),
        .package(
            url: "https://github.com/ml-explore/mlx-swift",
            .upToNextMinor(from: "0.33.0")
        ),
        .package(url: "https://github.com/huggingface/swift-transformers", from: "1.3.0"),
    ],
    targets: [
        .target(
            name: "MLXEmbeddingRuntime",
            dependencies: [
                .product(name: "MLX", package: "mlx-swift"),
                .product(name: "MLXEmbedders", package: "mlx-swift-lm"),
                .product(name: "MLXHuggingFace", package: "mlx-swift-lm"),
                .product(name: "MLXLMCommon", package: "mlx-swift-lm"),
                .product(name: "Tokenizers", package: "swift-transformers"),
            ]
        ),
        .executableTarget(
            name: "mlx-embeddings",
            dependencies: ["MLXEmbeddingRuntime"]
        ),
        .testTarget(
            name: "MLXEmbeddingRuntimeTests",
            dependencies: ["MLXEmbeddingRuntime"]
        ),
    ]
)
