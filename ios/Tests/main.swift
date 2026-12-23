// Runs on a Mac without Xcode or a phone: ios/test.sh
import CoreVideo
import Foundation

var failures = 0
func check(_ ok: Bool, _ what: String, line: Int = #line) {
    print(ok ? "ok    \(what)" : "FAIL  \(what) (line \(line))")
    if !ok { failures += 1 }
}

let psk = Data("0123456789AB".utf8)

// The same bytes as in link.rs and LinkTest.kt, so the sides cannot drift apart.
do {
    let sealer = Sealer(psk: psk, label: "c2s", salt: Data(0..<32))
    let sealed = try ["first", "again"].map { try sealer.seal(Data($0.utf8)).map { String(format: "%02x", $0) }.joined() }
    check(sealed == ["d8690ed46556179e12fd6f4122effa5d5e6874aedf", "370e53a95a5e687543b79910d619daf15feb7e137f"], "encrypts like the PC")
}

// A PC on the other end of a socket pair.
for (code, right) in [("0123456789AB", true), ("WRONG", false)] {
    var fds: [Int32] = [0, 0]
    socketpair(AF_UNIX, SOCK_STREAM, 0, &fds)
    let (pc, phone) = (Socket(fds[0]), Socket(fds[1]))
    let nonce = Data(repeating: 9, count: 16)
    try pc.write(Data("PHOKA002".utf8) + nonce)
    let link = try Link(phone, psk: psk)
    let salt = nonce + (try pc.read(16))
    let sealed = try Sealer(psk: Data(code.utf8), label: "c2s", salt: salt).seal(Data([1, 2]))
    try pc.write(UInt32(sealed.count).bytes + sealed)
    check((try? link.read()) == (right ? Data([1, 2]) : nil), right ? "right code is read" : "wrong code is refused")
    if right {
        try link.write(Data([3]))
        let length = Int(try pc.read(4).number(at: 0, as: UInt32.self))
        let answer = try Sealer(psk: psk, label: "s2c", salt: salt).open(pc.read(length))
        check(answer == Data([3]), "answer uses its own key")
    }
}

// The cases of PacerTest.kt.
let ms: Int64 = 1_000_000
let frame = 50_000 // 12 Mbit/s at 30 fps
func steady(_ p: Pacer, _ frames: ClosedRange<Int64>) -> Bool {
    frames.allSatisfy { i in
        p.sent(UInt64(i), bytes: frame, now: i * 33 * ms)
        p.acked(UInt64(i), now: (i * 33 + 20) * ms)
        return !p.paused
    }
}
/// Five frames unanswered, then answers every `gap` ms.
func stall(_ p: Pacer, _ first: Int64, _ gap: Int64) -> Bool {
    for i in 0..<5 as Range<Int64> { p.sent(UInt64(first + i), bytes: frame, now: (first + i) * 33 * ms) }
    var ok = p.paused
    for i in 0..<5 as Range<Int64> {
        p.acked(UInt64(first + i), now: (first * 33 + 400 + i * gap) * ms)
        ok = ok && p.paused == (i < 3)
    }
    return ok
}
do {
    let p = Pacer(max: 12_000_000)
    check(steady(p, 0...300) && p.bitrate == 12_000_000, "steady link keeps full quality")
}
do {
    let p = Pacer(max: 12_000_000)
    check((0...5).allSatisfy { stall(p, $0 * 30, 5) } && p.bitrate == 12_000_000, "freeze pauses but keeps quality")
}
do {
    let p = Pacer(max: 12_000_000)
    check(stall(p, 0, 50) && p.bitrate == 12_000_000, "one slow drain keeps quality")
    check(stall(p, 30, 50) && p.bitrate == 8_400_000, "two slow drains lower it")
    check(steady(p, 60...460) && p.bitrate == 12_000_000, "it recovers")
}
do {
    let p = Pacer(max: 1_000_000)
    for i in 0..<10 as Range<Int64> { p.sent(UInt64(i), bytes: frame, now: i * 33 * ms) }
    p.acked(99, now: 400 * ms)
    let paused = p.paused
    p.reset()
    check(paused && !p.paused, "unknown ack is ignored and reset resumes")
}

// The real hardware encoder, with moving grey frames.
do {
    let lock = NSLock()
    var out: [(key: Bool, id: UInt64, data: Data)] = []
    let encoder = try Encoder(width: 1280, height: 720, fps: 60, bitrate: 4_000_000, onFrame: { key, id, data in
        lock.withLock { out.append((key, id, data)) }
    }, onError: { check(false, $0) })
    for i in 0..<60 {
        var made: CVPixelBuffer?
        CVPixelBufferCreate(nil, 1280, 720, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
                            [kCVPixelBufferIOSurfacePropertiesKey: [:]] as CFDictionary, &made)
        let image = made!
        CVPixelBufferLockBaseAddress(image, [])
        for plane in 0...1 {
            let size = CVPixelBufferGetBytesPerRowOfPlane(image, plane) * CVPixelBufferGetHeightOfPlane(image, plane)
            memset(CVPixelBufferGetBaseAddressOfPlane(image, plane), plane == 0 ? Int32(40 + i * 2) : 128, size)
        }
        CVPixelBufferUnlockBaseAddress(image, [])
        if i == 30 { encoder.requestKeyframe() }
        if i == 40 { encoder.setBitrate(2_000_000) }
        encoder.encode(image, captureUs: 1_000_000 + UInt64(i) * 16_667)
        usleep(16_667)
    }
    encoder.close()
    /// NAL unit types in an Annex B access unit.
    func types(_ data: Data) -> [UInt8] {
        let b = [UInt8](data)
        return (0..<max(0, b.count - 4)).filter { b[$0..<($0 + 4)].elementsEqual([0, 0, 0, 1]) }.map { b[$0 + 4] & 31 }
    }
    check(out.count == 60, "every frame comes out (\(out.count))")
    check(out.map(\.id) == (0..<60).map { 1_000_000 + UInt64($0) * 16_667 }, "in order, with exact capture times")
    check(out.filter(\.key).map { ($0.id - 1_000_000) / 16_667 } == [0, 30], "keyframes only at the start and on request")
    check(out.filter(\.key).allSatisfy { types($0.data).starts(with: [7, 8]) && types($0.data).contains(5) }, "keyframes carry SPS and PPS")
    check(out.filter { !$0.key }.allSatisfy { types($0.data).contains(1) && !types($0.data).contains(5) }, "other frames do not")
    if CommandLine.arguments.count > 1 {
        try out.reduce(into: Data()) { $0 += $1.data }.write(to: URL(fileURLWithPath: CommandLine.arguments[1]))
    }
}

print(failures == 0 ? "all passed" : "\(failures) failed")
exit(failures == 0 ? 0 : 1)
