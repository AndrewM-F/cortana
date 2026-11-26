import Foundation
import Darwin
import MLXEmbeddingRuntime

@main
struct MLXEmbeddingsMain {
    static func main() async {
        guard CommandLine.arguments.count == 3,
              CommandLine.arguments[1] == "--model-dir"
        else {
            writeSanitizedError("INVALID_ARGUMENTS", to: .standardError)
            exit(2)
        }

        do {
            let modelDirectory = URL(filePath: CommandLine.arguments[2])
            let engine = try await LocalMLXEmbedder.load(from: modelDirectory)
            let service = ProtocolService(engine: engine)
            try writeLine(service.readyMessage(), to: .standardOutput)
            var reader = BoundedNDJSONReader(handle: .standardInput)
            while true {
                do {
                    guard let line = try reader.readLine() else {
                        return
                    }
                    let response = await service.handle(line)
                    try writeLine(response, to: .standardOutput)
                } catch NDJSONLineReaderError.lineTooLarge {
                    writeSanitizedError("REQUEST_TOO_LARGE", to: .standardOutput)
                    return
                } catch NDJSONLineReaderError.readFailed {
                    writeSanitizedError("INPUT_READ_FAILED", to: .standardOutput)
                    return
                }
            }
        } catch {
            writeSanitizedError("MODEL_LOAD_FAILED", to: .standardError)
            exit(1)
        }
    }
}

private func writeLine(_ data: Data, to handle: FileHandle) throws {
    guard data.count + 1 <= maximumResponseBytes else {
        writeSanitizedError("OUTPUT_TOO_LARGE", to: handle)
        return
    }
    handle.write(data)
    handle.write(Data([0x0A]))
}

private func writeSanitizedError(_ code: String, to handle: FileHandle) {
    let line = Data(#"{"ok":false,"error":"\#(code)"}"#.utf8)
    handle.write(line)
    handle.write(Data([0x0A]))
}
