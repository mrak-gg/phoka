package dev.phoka

private const val MAX_DELAY_NS = 100_000_000L
private const val MIN_BITRATE = 1_500_000

/**
 * Keeps delay from building up. The PC acknowledges every decoded frame; when the oldest one is still
 * unanswered after 100 ms the camera is paused before the encoder, so no late frames are ever queued.
 * Skipping there keeps the H.264 chain intact, which dropping encoded frames would not.
 *
 * Quality only drops when the link is too slow, not when it froze for a moment: less traffic would let
 * the Wi-Fi radios doze between frames and freeze more often. A slow link drains the backlog
 * slowly every time, so it takes two slow drains in a row.
 */
class Pacer(private var max: Int) {
    private class Frame(val id: Long, val time: Long, val bytes: Int)

    private val waiting = ArrayDeque<Frame>()
    private var drainStart = 0L
    private var drained = 0L
    private var slowDrains = 0
    private var lastCut = Long.MIN_VALUE / 2
    private var lastGrow = 0L
    var bitrate = max
        private set
    var paused = false
        private set

    @Synchronized fun limit(value: Int) {
        if (value == max) return
        max = value
        bitrate = value
    }

    @Synchronized fun sent(id: Long, bytes: Int, now: Long) {
        waiting += Frame(id, now, bytes)
        if (!paused && now - waiting.first().time > MAX_DELAY_NS) {
            paused = true
            drainStart = 0
            drained = 0
        }
    }

    /** Frames arrive in order, so this also settles everything before [id]. */
    @Synchronized fun acked(id: Long, now: Long) {
        if (waiting.none { it.id == id }) return
        var bytes = 0
        do {
            val frame = waiting.removeFirst()
            bytes += frame.bytes
        } while (frame.id != id)
        if (paused) {
            // The first answer only marks the start: its frame may have waited out a freeze.
            if (drainStart == 0L) drainStart = now else drained += bytes
            if (waiting.size <= 1) {
                paused = false
                val slow = drained > 0 && drained * 8e9 < (now - drainStart) * bitrate * 1.5
                slowDrains = if (slow) slowDrains + 1 else 0
                if (slowDrains >= 2) {
                    bitrate = (bitrate * 0.7).toInt().coerceAtLeast(minOf(MIN_BITRATE, max))
                    lastCut = now
                }
            }
        } else if (now - lastCut > 2_000_000_000 && now - lastGrow > 500_000_000) {
            bitrate = (bitrate * 1.08).toInt().coerceAtMost(max)
            lastGrow = now
        }
    }

    /** Encoder restarted: its remaining frames may never be answered. */
    @Synchronized fun reset() {
        waiting.clear()
        paused = false
    }
}
