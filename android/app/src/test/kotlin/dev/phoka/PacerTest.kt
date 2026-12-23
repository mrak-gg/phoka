package dev.phoka

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class PacerTest {
    private val ms = 1_000_000L
    private val frame = 50_000 // 12 Mbit/s at 30 fps

    private fun steady(p: Pacer, frames: LongRange) {
        for (i in frames) {
            p.sent(i, frame, i * 33 * ms)
            p.acked(i, (i * 33 + 20) * ms)
            assertFalse(p.paused)
        }
    }

    /** Five frames unanswered, then answers every [gap] ms. */
    private fun stall(p: Pacer, first: Long, gap: Long) {
        for (i in 0L..4) p.sent(first + i, frame, (first + i) * 33 * ms)
        assertTrue(p.paused)
        for (i in 0L..2) {
            p.acked(first + i, (first * 33 + 400 + i * gap) * ms)
            assertTrue(p.paused)
        }
        p.acked(first + 3, (first * 33 + 400 + 3 * gap) * ms)
        assertFalse(p.paused)
        p.acked(first + 4, (first * 33 + 400 + 4 * gap) * ms)
    }

    @Test fun steadyLinkKeepsFullQuality() {
        val p = Pacer(12_000_000)
        steady(p, 0L..300)
        assertEquals(12_000_000, p.bitrate)
    }

    @Test fun freezePausesButKeepsQuality() {
        val p = Pacer(12_000_000)
        for (i in 0L..5) stall(p, i * 30, 5) // 80 Mbit/s
        assertEquals(12_000_000, p.bitrate)
    }

    @Test fun slowLinkLowersQualityThenRecovers() {
        val p = Pacer(12_000_000)
        stall(p, 0, 50) // 8 Mbit/s
        assertEquals(12_000_000, p.bitrate)
        stall(p, 30, 50)
        assertEquals(8_400_000, p.bitrate)
        steady(p, 60L..460)
        assertEquals(12_000_000, p.bitrate)
    }

    @Test fun unknownAckIsIgnoredAndResetResumes() {
        val p = Pacer(1_000_000)
        for (i in 0L..9) p.sent(i, frame, i * 33 * ms)
        p.acked(99, 400 * ms)
        assertTrue(p.paused)
        p.reset()
        assertFalse(p.paused)
    }
}
