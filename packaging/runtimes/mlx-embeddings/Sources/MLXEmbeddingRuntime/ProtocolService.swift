import Foundation

public let maximumRequestBytes = 1_048_576
public let maximumTextBytes = 131_072
public let maximumContextTokens = 32_768
public let maximumEmbeddingDimension = 1_024
public let maximumResponseBytes = 65_536

public struct GPUMemoryMetrics: Codable, Equatable, Sendable {
    public let activeBytes: UInt64
    public let cachedBytes: UInt64
    public let peakBytes: UInt64
    public let allocatedBytes: UInt64

    public init(activeBytes: UInt64, cachedBytes: UInt64, peakBytes: UInt64) {
        self.activeBytes = activeBytes
        self.cachedBytes = cachedBytes
        self.peakBytes = peakBytes
        self.allocatedBytes = activeBytes.addingReportingOverflow(cachedBytes).overflow
            ? UInt64.max
            : activeBytes + cachedBytes
    }

    enum CodingKeys: String, CodingKey {
        case activeBytes = "active_bytes"
        case cachedBytes = "cached_bytes"
        case peakBytes = "peak_bytes"
        case allocatedBytes = "allocated_bytes"
    }
}

public struct InferenceOutcome: Equatable, Sendable {
    public let tokenCount: Int
    public let embedding: [Float]?

    public init(tokenCount: Int, embedding: [Float]?) {
        self.tokenCount = tokenCount
        self.embedding = embedding
    }
}

public protocol EmbeddingEngine: Sendable {
    var dimension: Int { get }
    var contextLimit: Int { get }
    var memoryMetrics: GPUMemoryMetrics { get }
    func infer(text: String, includeEmbedding: Bool) async throws -> InferenceOutcome
}

public struct ProtocolService {
    private let engine: any EmbeddingEngine

    public init(engine: any EmbeddingEngine) {
        self.engine = engine
    }

    public func readyMessage() -> Data {
        encode(Response(
            ok: true,
            op: "ready",
            dimension: engine.dimension,
            contextLimit: engine.contextLimit,
            tokenCount: nil,
            embedding: nil,
            memory: engine.memoryMetrics,
            error: nil
        ))
    }

    public func handle(_ line: Data) async -> Data {
        guard line.count <= maximumRequestBytes else {
            return failure("REQUEST_TOO_LARGE")
        }
        guard let object = try? JSONSerialization.jsonObject(with: line),
              let request = object as? [String: Any],
              let op = request["op"] as? String
        else {
            return failure("INVALID_REQUEST")
        }

        switch op {
        case "info":
            guard Set(request.keys) == ["op"] else {
                return failure("INVALID_REQUEST")
            }
            return encode(Response(
                ok: true,
                op: op,
                dimension: engine.dimension,
                contextLimit: engine.contextLimit,
                tokenCount: nil,
                embedding: nil,
                memory: engine.memoryMetrics,
                error: nil
            ))
        case "tokenize", "embed":
            guard Set(request.keys) == ["op", "text"],
                  let text = request["text"] as? String,
                  !text.isEmpty
            else {
                return failure("INVALID_REQUEST")
            }
            guard text.utf8.count <= maximumTextBytes else {
                return failure("TEXT_TOO_LARGE")
            }
            guard engine.dimension == maximumEmbeddingDimension,
                  1...maximumContextTokens ~= engine.contextLimit
            else {
                return failure("MODEL_METADATA_INVALID")
            }
            do {
                let outcome = try await engine.infer(text: text, includeEmbedding: op == "embed")
                guard 1...engine.contextLimit ~= outcome.tokenCount else {
                    return failure("CONTEXT_LIMIT")
                }
                let vector: [Double]?
                if op == "embed" {
                    guard let embedding = outcome.embedding,
                          embedding.count == engine.dimension,
                          embedding.allSatisfy(\.isFinite)
                    else {
                        return failure("MODEL_OUTPUT_INVALID")
                    }
                    vector = embedding.map(Double.init)
                } else {
                    guard outcome.embedding == nil else {
                        return failure("MODEL_OUTPUT_INVALID")
                    }
                    vector = nil
                }
                return encode(Response(
                    ok: true,
                    op: op,
                    dimension: engine.dimension,
                    contextLimit: engine.contextLimit,
                    tokenCount: outcome.tokenCount,
                    embedding: vector,
                    memory: engine.memoryMetrics,
                    error: nil
                ))
            } catch let error as RuntimeFailure {
                return failure(error.code)
            } catch {
                return failure("INFERENCE_FAILED")
            }
        default:
            return failure("INVALID_REQUEST")
        }
    }

    private func failure(_ code: String) -> Data {
        encode(Response(
            ok: false,
            op: nil,
            dimension: nil,
            contextLimit: nil,
            tokenCount: nil,
            embedding: nil,
            memory: nil,
            error: code
        ))
    }

    private func encode(_ response: Response) -> Data {
        guard let encoded = try? JSONEncoder().encode(response),
              encoded.count + 1 <= maximumResponseBytes
        else {
            return Data(#"{"ok":false,"error":"OUTPUT_TOO_LARGE"}"#.utf8)
        }
        return encoded
    }
}

public enum RuntimeFailure: Error, Sendable {
    case contextLimit
    case modelDirectoryInvalid
    case inferenceFailed

    fileprivate var code: String {
        switch self {
        case .contextLimit:
            "CONTEXT_LIMIT"
        case .modelDirectoryInvalid:
            "MODEL_DIRECTORY_INVALID"
        case .inferenceFailed:
            "INFERENCE_FAILED"
        }
    }
}

private struct Response: Encodable, Sendable {
    let ok: Bool
    let op: String?
    let dimension: Int?
    let contextLimit: Int?
    let tokenCount: Int?
    let embedding: [Double]?
    let memory: GPUMemoryMetrics?
    let error: String?

    enum CodingKeys: String, CodingKey {
        case ok
        case op
        case dimension
        case contextLimit = "context_limit"
        case tokenCount = "token_count"
        case embedding
        case memory
        case error
    }
}
