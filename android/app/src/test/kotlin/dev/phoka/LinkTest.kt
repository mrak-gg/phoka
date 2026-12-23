package dev.phoka

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Test
import java.io.ByteArrayOutputStream
import java.io.PipedInputStream
import java.io.PipedOutputStream
import java.nio.ByteBuffer
import javax.crypto.Cipher

class LinkTest {
    private val psk = "0123456789AB".toByteArray()

    /** The same bytes as in the PC's link.rs, so the two sides cannot drift apart. */
    @Test fun encryptsLikeThePc() {
        val sealer = Sealer(deriveKey(psk, "c2s", ByteArray(32) { it.toByte() }), Cipher.ENCRYPT_MODE)
        val sealed = listOf("first", "again").map { text -> sealer.run(text.toByteArray()).joinToString("") { "%02x".format(it) } }
        assertEquals(listOf("d8690ed46556179e12fd6f4122effa5d5e6874aedf", "370e53a95a5e687543b79910d619daf15feb7e137f"), sealed)
    }

    @Test fun eachDirectionHasItsOwnKey() {
        val toPhone = PipedOutputStream()
        val fromPhone = ByteArrayOutputStream()
        val input = PipedInputStream(toPhone)
        val nonce = ByteArray(16) { 9 }
        toPhone.write("PHOKA002".toByteArray() + nonce)
        val link = Link(input, fromPhone, psk) {}
        val salt = nonce + fromPhone.toByteArray()
        fromPhone.reset()

        val sealed = Sealer(deriveKey(psk, "c2s", salt), Cipher.ENCRYPT_MODE).run(byteArrayOf(1, 2))
        toPhone.write(ByteBuffer.allocate(4 + sealed.size).putInt(sealed.size).put(sealed).array())
        assertArrayEquals(byteArrayOf(1, 2), link.read())

        link.write(byteArrayOf(3))
        val answer = fromPhone.toByteArray()
        assertEquals(answer.size - 4, ByteBuffer.wrap(answer).getInt())
        assertArrayEquals(byteArrayOf(3), Sealer(deriveKey(psk, "s2c", salt), Cipher.DECRYPT_MODE).run(answer.copyOfRange(4, answer.size)))
    }
}
