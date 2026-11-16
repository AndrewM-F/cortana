import Foundation
import Darwin

public struct BoundedNDJSONReader {
    private let handle: FileHandle
    private var pending = Data()

    public init(handle: FileHandle) {
        self.handle = handle
    }

    public mutating func readLine() throws -> Data? {
        while true {
            if let newline = pending.firstIndex(of: 0x0A) {
                guard newline <= maximumRequestBytes else {
                    throw NDJSONLineReaderError.lineTooLarge
                }
                var line = Data(pending[..<newline])
                pending.removeSubrange(...newline)
                if line.last == 0x0D {
                    line.removeLast()
                }
                return line
            }
            guard pending.count <= maximumRequestBytes else {
                throw NDJSONLineReaderError.lineTooLarge
            }
            var buffer = [UInt8](repeating: 0, count: min(4_096, maximumRequestBytes + 1 - pending.count))
            let count = buffer.withUnsafeMutableBytes { bytes in
                Darwin.read(handle.fileDescriptor, bytes.baseAddress, bytes.count)
            }
            if count < 0 {
                if errno == EINTR {
                    continue
                }
                throw NDJSONLineReaderError.readFailed
            }
            guard count > 0 else {
                guard !pending.isEmpty else {
                    return nil
                }
                let lastLine = pending
                pending.removeAll(keepingCapacity: false)
                return lastLine
            }
            pending.append(contentsOf: buffer.prefix(count))
        }
    }
}

public enum NDJSONLineReaderError: Error {
    case lineTooLarge
    case readFailed
}
