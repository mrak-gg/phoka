import Foundation

private let maxDelay: Int64 = 100_000_000
private let minBitrate = 1_500_000

/// Keeps delay from building up. The PC acknowledges every decoded frame; when the oldest one is still
/// unanswered after 100 ms the camera is paused before the encoder, so no late frames are ever queued.
/// Skipping there keeps the H.264 chain intact, which dropping encoded frames would not.
///
/// Quality only drops when the link is too slow, not when it froze for a moment. A slow link drains the
/// backlog slowly every time, so it takes two slow drains in a row. Same rules as the Android app's Pacer.kt.
final class Pacer: @unchecked Sendable {
    private struct Frame {
        let id: UInt64
        let time: Int64
        let bytes: Int
    }

    private let lock = NSLock()
    private var max: Int
    private var rate: Int
    private var stopped = false
    private var waiting: [Frame] = []
    private var drainStart: Int64 = 0
    private var drained = 0
    private var slowDrains = 0
    private var lastCut = Int64.min / 2
    private var lastGrow: Int64 = 0

    init(max: Int) { (self.max, rate) = (max, max) }

    var bitrate: Int { lock.withLock { rate } }
    var paused: Bool { lock.withLock { stopped } }

    func limit(_ value: Int) {
        lock.withLock {
            if value != max { (max, rate) = (value, value) }
        }
    }

    /// Times are in nanoseconds.
    func sent(_ id: UInt64, bytes: Int, now: Int64) {
        lock.withLock {
            waiting.append(Frame(id: id, time: now, bytes: bytes))
            if !stopped && now - waiting[0].time > maxDelay {
                (stopped, drainStart, drained) = (true, 0, 0)
            }
        }
    }

    /// Frames arrive in order, so this also settles everything before `id`.
    func acked(_ id: UInt64, now: Int64) {
        lock.withLock {
            guard let index = waiting.firstIndex(where: { $0.id == id }) else { return }
            let bytes = waiting[...index].reduce(0) { $0 + $1.bytes }
            waiting.removeFirst(index + 1)
            if stopped {
                // The first answer only marks the start: its frame may have waited out a freeze.
                if drainStart == 0 { drainStart = now } else { drained += bytes }
                if waiting.count <= 1 {
                    stopped = false
                    let slow = drained > 0 && Double(drained) * 8e9 < Double(now - drainStart) * Double(rate) * 1.5
                    slowDrains = slow ? slowDrains + 1 : 0
                    if slowDrains >= 2 {
                        rate = Swift.max(Int(Double(rate) * 0.7), min(minBitrate, max))
                        lastCut = now
                    }
                }
            } else if now - lastCut > 2_000_000_000 && now - lastGrow > 500_000_000 {
                rate = min(Int(Double(rate) * 1.08), max)
                lastGrow = now
            }
        }
    }

    /// Encoder restarted: its remaining frames may never be answered.
    func reset() {
        lock.withLock {
            waiting.removeAll()
            stopped = false
        }
    }
}
