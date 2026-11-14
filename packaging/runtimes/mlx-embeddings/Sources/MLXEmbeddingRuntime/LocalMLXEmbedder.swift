import Foundation
import MLX
import MLXEmbedders
import MLXHuggingFace
import MLXLMCommon
import Tokenizers

public final class LocalMLXEmbedder: EmbeddingEngine, @unchecked Sendable {
    public let dimension: Int
    public let contextLimit: Int

    private let container: EmbedderModelContainer

    private init(container: EmbedderModelContainer, dimension: Int, contextLimit: Int) {
        self.container = container
        self.dimension = dimension
        self.contextLimit = contextLimit
    }

    public var memoryMetrics: GPUMemoryMetrics {
        let snapshot = Memory.snapshot()
        return GPUMemoryMetrics(
            activeBytes: UInt64(max(0, snapshot.activeMemory)),
            cachedBytes: UInt64(max(0, snapshot.cacheMemory)),
            peakBytes: UInt64(max(0, snapshot.peakMemory))
        )
    }

    public static func load(from modelDirectory: URL) async throws -> LocalMLXEmbedder {
        let metadata = try ModelMetadata.read(from: modelDirectory)
        let container = try await EmbedderModelFactory.shared.loadContainer(
            from: modelDirectory,
            using: #huggingFaceTokenizerLoader()
        )
        return LocalMLXEmbedder(
            container: container,
            dimension: metadata.dimension,
            contextLimit: metadata.contextLimit
        )
    }

    public func infer(text: String, includeEmbedding: Bool) async throws -> InferenceOutcome {
        let contextLimit = contextLimit
        let dimension = dimension
        let outcome: Result<InferenceOutcome, RuntimeFailure> = await container.perform { context in
            let tokens = context.tokenizer.encode(text: text)
            guard !tokens.isEmpty, tokens.count <= contextLimit else {
                return .failure(.contextLimit)
            }
            guard includeEmbedding else {
                return .success(InferenceOutcome(tokenCount: tokens.count, embedding: nil))
            }
            let input = MLXArray(tokens).expandedDimensions(axis: 0)
            let output = context.model(
                input,
                positionIds: nil,
                tokenTypeIds: nil,
                attentionMask: nil
            )
            let pooled = context.pooling(output, normalize: true)
            eval(pooled)
            let vector = pooled.asArray(Float.self)
            guard vector.count == dimension, vector.allSatisfy(\.isFinite) else {
                return .failure(.inferenceFailed)
            }
            return .success(InferenceOutcome(tokenCount: tokens.count, embedding: vector))
        }
        return try outcome.get()
    }
}

struct ModelMetadata {
    let dimension: Int
    let contextLimit: Int

    static func read(from directory: URL) throws -> ModelMetadata {
        let pathComponents = directory.pathComponents
        let rootValues = try? directory.resourceValues(forKeys: [.isDirectoryKey, .isSymbolicLinkKey])
        guard directory.isFileURL,
              directory.path.hasPrefix("/"),
              !pathComponents.contains("."),
              !pathComponents.contains(".."),
              rootValues?.isDirectory == true,
              rootValues?.isSymbolicLink != true
        else {
            throw RuntimeFailure.modelDirectoryInvalid
        }

        let fileManager = FileManager.default
        guard let attributes = try? fileManager.attributesOfItem(atPath: directory.path),
              attributes[.type] as? FileAttributeType == .typeDirectory
        else {
            throw RuntimeFailure.modelDirectoryInvalid
        }
        try validateTree(directory)

        let configURL = directory.appending(path: "config.json", directoryHint: .notDirectory)
        let weightURL = directory.appending(path: "model.safetensors", directoryHint: .notDirectory)
        let tokenizerURL = directory.appending(path: "tokenizer.json", directoryHint: .notDirectory)
        guard fileManager.fileExists(atPath: configURL.path),
              fileManager.fileExists(atPath: weightURL.path),
              fileManager.fileExists(atPath: tokenizerURL.path),
              let configAttributes = try? fileManager.attributesOfItem(atPath: configURL.path),
              let configSize = configAttributes[.size] as? NSNumber,
              configSize.intValue <= 1_048_576,
              let data = try? Data(contentsOf: configURL, options: .mappedIfSafe),
              let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let dimension = object["hidden_size"] as? Int,
              dimension == maximumEmbeddingDimension,
              let declaredContext = object["max_position_embeddings"] as? Int,
              declaredContext > 0
        else {
            throw RuntimeFailure.modelDirectoryInvalid
        }
        return ModelMetadata(
            dimension: dimension,
            contextLimit: min(declaredContext, maximumContextTokens)
        )
    }

    private static func validateTree(_ directory: URL) throws {
        guard let enumerator = FileManager.default.enumerator(
            at: directory,
            includingPropertiesForKeys: [.isDirectoryKey, .isRegularFileKey, .isSymbolicLinkKey],
            options: []
        ) else {
            throw RuntimeFailure.modelDirectoryInvalid
        }
        var count = 0
        for case let file as URL in enumerator {
            count += 1
            guard count <= 4_096,
                  file.pathComponents.count - directory.pathComponents.count <= 16,
                  let values = try? file.resourceValues(forKeys: [
                      .isDirectoryKey,
                      .isRegularFileKey,
                      .isSymbolicLinkKey,
                  ]),
                  values.isSymbolicLink != true,
                  values.isDirectory == true || values.isRegularFile == true
            else {
                throw RuntimeFailure.modelDirectoryInvalid
            }
        }
    }
}
