import Foundation
import zlib

/// RFC 1952 Gzip compressor using system libz (zero third-party dependencies).
enum GzipHelper {
    static func compress(_ data: Data) -> Data? {
        guard !data.isEmpty else { return Data() }

        var stream = z_stream()
        var status = deflateInit2_(
            &stream,
            Z_DEFAULT_COMPRESSION,
            Z_DEFLATED,
            MAX_WBITS + 16, // +16 writes standard RFC 1952 Gzip header & trailer
            MAX_MEM_LEVEL,
            Z_DEFAULT_STRATEGY,
            ZLIB_VERSION,
            Int32(MemoryLayout<z_stream>.size)
        )
        guard status == Z_OK else { return nil }
        defer { deflateEnd(&stream) }

        let chunkSize = 64 * 1024
        var compressed = Data()
        compressed.reserveCapacity(max(1024, data.count / 4))

        data.withUnsafeBytes { (rawBuffer: UnsafeRawBufferPointer) in
            guard let baseAddr = rawBuffer.bindMemory(to: Bytef.self).baseAddress else { return }
            stream.next_in = UnsafeMutablePointer<Bytef>(mutating: baseAddr)
            stream.avail_in = uInt(data.count)

            var outBuffer = [UInt8](repeating: 0, count: chunkSize)
            repeat {
                let written: Int = outBuffer.withUnsafeMutableBytes { outRaw in
                    guard let outPtr = outRaw.bindMemory(to: Bytef.self).baseAddress else { return 0 }
                    stream.next_out = outPtr
                    stream.avail_out = uInt(chunkSize)
                    status = deflate(&stream, Z_FINISH)
                    return chunkSize - Int(stream.avail_out)
                }
                if written > 0 {
                    compressed.append(contentsOf: outBuffer[0..<written])
                }
            } while status == Z_OK
        }

        return status == Z_STREAM_END ? compressed : nil
    }
}
