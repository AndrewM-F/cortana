import Foundation
import Dispatch
import XCTest

@testable import MLXEmbeddingRuntime

final class ProtocolServiceTests: XCTestCase {
    func testInfoAndEmbeddingExposeDimensionAndAllocatorMetricsWithoutEchoingText() async throws {
        let service = ProtocolService(engine: FixtureEngine())

        let info = try json(await service.handle(Data(#"{"op":"info"}"#.utf8)))
        XCTAssertEqual(info["dimension"] as? Int, 1_024)
        XCTAssertEqual(info["context_limit"] as? Int, 512)
        XCTAssertEqual((info["memory"] as? [String: UInt64])?["allocated_bytes"], 300)

        let privateText = "synthetic text must not be echoed 7d4fd1"
        let response = await service.handle(Data(
            #"{"op":"embed","text":"synthetic text must not be echoed 7d4fd1"}"#.utf8
        ))
        let embedding = try json(response)
        XCTAssertEqual(embedding["ok"] as? Bool, true)
        XCTAssertEqual(embedding["token_count"] as? Int, 3)
        XCTAssertEqual((embedding["embedding"] as? [Double])?.count, 1_024)
        XCTAssertFalse(String(decoding: response, as: UTF8.self).contains(privateText))
    }

    func testTokenizeAndEmbedAreSingleItemOperations() async throws {
        let engine = FixtureEngine()
        let service = ProtocolService(engine: engine)

        let tokenized = try json(await service.handle(Data(#"{"op":"tokenize","text":"one two"}"#.utf8)))
        XCTAssertEqual(tokenized["token_count"] as? Int, 3)
        XCTAssertNil(tokenized["embedding"])

        let batchRequest = await service.handle(Data(
            #"{"op":"embed","texts":["one","two"]}"#.utf8
        ))
        XCTAssertEqual(try json(batchRequest)["error"] as? String, "INVALID_REQUEST")
    }

    func testProtocolRejectsUnknownFieldsOversizedTextAndOversizedRequest() async throws {
        let service = ProtocolService(engine: FixtureEngine())

        let unknown = await service.handle(Data(#"{"op":"info","path":"/private/model"}"#.utf8))
        XCTAssertEqual(try json(unknown)["error"] as? String, "INVALID_REQUEST")

        let oversizedText = String(repeating: "x", count: maximumTextBytes + 1)
        let body = try JSONSerialization.data(withJSONObject: ["op": "tokenize", "text": oversizedText])
        let oversizedTextResponse = await service.handle(body)
        XCTAssertEqual(try json(oversizedTextResponse)["error"] as? String, "TEXT_TOO_LARGE")

        let oversizedRequest = Data(repeating: 0x20, count: maximumRequestBytes + 1)
        let oversizedRequestResponse = await service.handle(oversizedRequest)
        XCTAssertEqual(
            try json(oversizedRequestResponse)["error"] as? String,
            "REQUEST_TOO_LARGE"
        )
    }

    func testProtocolRejectsContextOverflowAndInvalidVectors() async throws {
        let contextFailure = ProtocolService(engine: FixtureEngine(tokenCount: 513))
        let contextResponse = await contextFailure.handle(Data(#"{"op":"embed","text":"x"}"#.utf8))
        XCTAssertEqual(try json(contextResponse)["error"] as? String, "CONTEXT_LIMIT")

        let shortVector = ProtocolService(engine: FixtureEngine(embedding: [0.5]))
        let shortResponse = await shortVector.handle(Data(#"{"op":"embed","text":"x"}"#.utf8))
        XCTAssertEqual(try json(shortResponse)["error"] as? String, "MODEL_OUTPUT_INVALID")

        let nonfinite = ProtocolService(engine: FixtureEngine(embedding: [Float.nan]))
        let nonfiniteResponse = await nonfinite.handle(Data(#"{"op":"embed","text":"x"}"#.utf8))
        XCTAssertEqual(try json(nonfiniteResponse)["error"] as? String, "MODEL_OUTPUT_INVALID")
    }

    func testLineReaderPreservesMultipleLinesAndRejectsAnUnboundedLine() throws {
        let firstPath = temporaryFile(contents: Data("one\r\ntwo\n".utf8))
        defer { try? FileManager.default.removeItem(at: firstPath) }
        var reader = BoundedNDJSONReader(handle: try FileHandle(forReadingFrom: firstPath))
        XCTAssertEqual(try reader.readLine(), Data("one".utf8))
        XCTAssertEqual(try reader.readLine(), Data("two".utf8))
        XCTAssertNil(try reader.readLine())

        let oversizedPath = temporaryFile(contents: Data(repeating: 0x78, count: maximumRequestBytes + 100))
        defer { try? FileManager.default.removeItem(at: oversizedPath) }
        var oversizedReader = BoundedNDJSONReader(
            handle: try FileHandle(forReadingFrom: oversizedPath)
        )
        XCTAssertThrowsError(try oversizedReader.readLine()) { error in
            XCTAssertTrue(error is NDJSONLineReaderError)
        }
    }

    func testLineReaderReturnsShortLineWhilePipeWriterRemainsOpen() throws {
        let pipe = Pipe()
        let readDescriptor = pipe.fileHandleForReading.fileDescriptor
        let result = ReadResult()
        let completed = expectation(description: "line reader returns with an open writer")
        DispatchQueue.global().async {
            var reader = BoundedNDJSONReader(
                handle: FileHandle(fileDescriptor: readDescriptor, closeOnDealloc: false)
            )
            do {
                result.set(.success(try reader.readLine()))
            } catch {
                result.set(.failure(error))
            }
            completed.fulfill()
        }

        pipe.fileHandleForWriting.write(Data("one short line\n".utf8))
        guard XCTWaiter.wait(for: [completed], timeout: 1) == .completed else {
            pipe.fileHandleForWriting.closeFile()
            XCTFail("reader waited for EOF instead of returning the short line")
            return
        }
        XCTAssertEqual(try result.get(), Data("one short line".utf8))
        pipe.fileHandleForWriting.closeFile()
        pipe.fileHandleForReading.closeFile()
    }

    func testModelDirectoryAcceptsPrivateTmpAliasAndRejectsTraversalComponents() throws {
        let directory = URL(filePath: "/tmp/cortana-mlx-metadata-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false)
        defer { try? FileManager.default.removeItem(at: directory) }
        try Data(#"{"hidden_size":1024,"max_position_embeddings":8192}"#.utf8)
            .write(to: directory.appending(path: "config.json"))
        try Data().write(to: directory.appending(path: "model.safetensors"))
        try Data().write(to: directory.appending(path: "tokenizer.json"))

        let privateAlias = URL(filePath: "/private\(directory.path)")
        let metadata = try ModelMetadata.read(from: privateAlias)
        XCTAssertEqual(metadata.dimension, 1_024)
        XCTAssertEqual(metadata.contextLimit, 8_192)

        let traversing = URL(
            filePath: "/private/tmp/\(directory.lastPathComponent)/../\(directory.lastPathComponent)"
        )
        XCTAssertThrowsError(try ModelMetadata.read(from: traversing))
    }

    func testModelDirectoryRejectsHiddenSymlinks() throws {
        let directory = URL(filePath: "/tmp/cortana-mlx-hidden-entry-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false)
        defer { try? FileManager.default.removeItem(at: directory) }
        try Data(#"{"hidden_size":1024,"max_position_embeddings":8192}"#.utf8)
            .write(to: directory.appending(path: "config.json"))
        try Data().write(to: directory.appending(path: "model.safetensors"))
        try Data().write(to: directory.appending(path: "tokenizer.json"))
        let target = directory.appending(path: "outside.txt")
        try Data("fixture".utf8).write(to: target)
        try FileManager.default.createSymbolicLink(
            at: directory.appending(path: ".hidden-escape"),
            withDestinationURL: target
        )

        XCTAssertThrowsError(try ModelMetadata.read(from: directory))
    }

    private func json(_ data: Data) throws -> [String: Any] {
        try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
    }

    private func temporaryFile(contents: Data) -> URL {
        let path = FileManager.default.temporaryDirectory
            .appendingPathComponent("mlx-protocol-\(UUID().uuidString).fixture")
        try! contents.write(to: path)
        return path
    }
}

private final class ReadResult: @unchecked Sendable {
    private let lock = NSLock()
    private var result: Result<Data?, Error>?

    func set(_ result: Result<Data?, Error>) {
        lock.lock()
        self.result = result
        lock.unlock()
    }

    func get() throws -> Data? {
        lock.lock()
        defer { lock.unlock() }
        return try XCTUnwrap(result).get()
    }
}

private struct FixtureEngine: EmbeddingEngine {
    let dimension = 1_024
    let contextLimit: Int
    let tokenCount: Int
    let vector: [Float]
    let memoryMetrics = GPUMemoryMetrics(activeBytes: 100, cachedBytes: 200, peakBytes: 400)

    init(
        contextLimit: Int = 512,
        tokenCount: Int = 3,
        embedding: [Float]? = nil
    ) {
        self.contextLimit = contextLimit
        self.tokenCount = tokenCount
        self.vector = embedding ?? Array(repeating: 0.25, count: 1_024)
    }

    func infer(text: String, includeEmbedding: Bool) async throws -> InferenceOutcome {
        InferenceOutcome(tokenCount: tokenCount, embedding: includeEmbedding ? vector : nil)
    }
}
