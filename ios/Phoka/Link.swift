import CryptoKit
import Foundation

// Wire format, mirrored in desktop/phoka/src/link.rs and android/.../Link.kt.
// Client hello: "PHOKA002" + 16-byte nonce. Server hello: 16-byte nonce.
// Then messages: u32 length, body. Body = type byte + payload, sealed with AES-256-GCM.
enum Message {
    static let json: UInt8 = 1 // phone: info, pc: settings
    static let video: UInt8 = 2 // phone: key flag byte, u64 capture time in us, Annex B access unit
    static let status: UInt8 = 3 // phone: status json
    static let ping: UInt8 = 4 // pc: keepalive with its u64 clock. phone: that value back, then its own u64 clock in us
    static let keyframe: UInt8 = 5 // pc: decoder needs a keyframe
    static let ack: UInt8 = 6 // pc: u64 capture time of a decoded frame
}

private let magic = Data("PHOKA002".utf8)
private let maxIncoming = 64 * 1024

struct LinkError: Error, CustomStringConvertible {
    let description: String
    init(_ description: String) { self.description = description }
    static func errno(_ what: String) -> LinkError { LinkError("\(what): \(String(cString: strerror(Darwin.errno)))") }
}

/// Owns a connected TCP socket. The descriptor closes with the last reference, so no thread can use a recycled one.
final class Socket: @unchecked Sendable {
    let fd: Int32
    init(_ fd: Int32) { self.fd = fd }
    deinit { Darwin.close(fd) }

    /// Wakes blocked reads and writes on other threads.
    func shutdown() { _ = Darwin.shutdown(fd, SHUT_RDWR) }

    func read(_ count: Int) throws -> Data {
        var data = Data(count: count)
        try data.withUnsafeMutableBytes { buffer in
            var done = 0
            while done < count {
                let n = recv(fd, buffer.baseAddress! + done, count - done, 0)
                if n < 0 && errno == EINTR { continue }
                if n == 0 { throw LinkError("closed") }
                if n < 0 { throw LinkError.errno("read") }
                done += n
            }
        }
        return data
    }

    func write(_ data: Data) throws {
        try data.withUnsafeBytes { buffer in
            var done = 0
            while done < buffer.count {
                let n = send(fd, buffer.baseAddress! + done, buffer.count - done, 0)
                if n < 0 && errno == EINTR { continue }
                if n <= 0 { throw LinkError.errno("write") }
                done += n
            }
        }
    }
}

/// One framed, encrypted connection. Read from one thread, write from one other.
final class Link: @unchecked Sendable {
    private let socket: Socket
    private let rx: Sealer
    private let tx: Sealer

    init(_ socket: Socket, psk: Data) throws {
        self.socket = socket
        let hello = try socket.read(24)
        guard hello.prefix(8) == magic else { throw LinkError("bad hello") }
        let nonce = Data((0..<16).map { _ in UInt8.random(in: 0...255) }) // the system generator is cryptographically secure
        let salt = hello.suffix(16) + nonce
        rx = Sealer(psk: psk, label: "c2s", salt: salt)
        tx = Sealer(psk: psk, label: "s2c", salt: salt)
        try socket.write(nonce)
    }

    /// Throws on a wrong pairing code, because the tag will not verify.
    func read() throws -> Data {
        let length = Int(try socket.read(4).number(at: 0, as: UInt32.self))
        guard (1...maxIncoming).contains(length) else { throw LinkError("bad length \(length)") }
        let plain = try rx.open(socket.read(length))
        if plain.isEmpty { throw LinkError("empty message") }
        return plain
    }

    func write(_ body: Data) throws {
        let sealed = try tx.seal(body)
        // One write, so the length does not travel as its own packet.
        try socket.write(UInt32(sealed.count).bytes + sealed)
    }

    func close() { socket.shutdown() }
}

/// AES-GCM with a counter nonce; the key is unique per connection and direction.
final class Sealer {
    private let key: SymmetricKey
    private var counter: UInt64 = 0

    init(psk: Data, label: String, salt: Data) {
        key = SymmetricKey(data: HMAC<SHA256>.authenticationCode(for: Data(label.utf8) + salt, using: SymmetricKey(data: psk)))
    }

    private func nonce() throws -> AES.GCM.Nonce {
        defer { counter += 1 }
        return try AES.GCM.Nonce(data: Data(count: 4) + counter.bytes)
    }

    func seal(_ data: Data) throws -> Data {
        let box = try AES.GCM.seal(data, using: key, nonce: nonce())
        return box.ciphertext + box.tag
    }

    func open(_ data: Data) throws -> Data {
        guard data.count >= 16 else { throw LinkError("message too short") }
        return try AES.GCM.open(.init(nonce: nonce(), ciphertext: data.dropLast(16), tag: data.suffix(16)), using: key)
    }
}

extension FixedWidthInteger {
    var bytes: Data { withUnsafeBytes(of: bigEndian) { Data($0) } }
}

extension Data {
    /// Big endian. The caller checks the length.
    func number<T: FixedWidthInteger>(at offset: Int, as: T.Type) -> T {
        dropFirst(offset).prefix(T.bitWidth / 8).reduce(0) { $0 << 8 | T($1) }
    }
}
