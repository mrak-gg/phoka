package dev.phoka

import java.io.Closeable
import java.io.DataInputStream
import java.io.DataOutputStream
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.nio.ByteBuffer
import java.security.SecureRandom
import javax.crypto.Cipher
import javax.crypto.Mac
import javax.crypto.spec.GCMParameterSpec
import javax.crypto.spec.SecretKeySpec

// Wire format, mirrored in desktop/phoka/src/link.rs.
// Client hello: "PHOKA002" + 16-byte nonce. Server hello: 16-byte nonce.
// Then messages: u32 length, body. Body = type byte + payload, sealed with AES-256-GCM on Wi-Fi.
const val MSG_JSON: Byte = 1 // phone: info, pc: settings
const val MSG_VIDEO: Byte = 2 // phone: key flag byte, u64 capture time in us, Annex B access unit
const val MSG_STATUS: Byte = 3 // phone: status json
const val MSG_PING: Byte = 4 // pc: keepalive with its u64 clock. phone: that value back, then its own u64 clock in us
const val MSG_KEYFRAME: Byte = 5 // pc: decoder needs a keyframe
const val MSG_ACK: Byte = 6 // pc: u64 capture time of a decoded frame

private val MAGIC = "PHOKA002".toByteArray()
private const val MAX_INCOMING = 64 * 1024

/** One framed connection. [psk] is null for USB, where the peer is already known to be adbd. */
class Link(input: InputStream, output: OutputStream, psk: ByteArray?, private val socket: Closeable) : Closeable {
    private val inp = DataInputStream(input)
    private val out = DataOutputStream(output)
    private var rx: Sealer? = null
    private var tx: Sealer? = null

    init {
        val hello = ByteArray(24)
        inp.readFully(hello)
        if (!hello.copyOf(8).contentEquals(MAGIC)) throw IOException("bad hello")
        val nonce = ByteArray(16).also { SecureRandom().nextBytes(it) }
        if (psk != null) {
            val salt = hello.copyOfRange(8, 24) + nonce
            rx = Sealer(deriveKey(psk, "c2s", salt), Cipher.DECRYPT_MODE)
            tx = Sealer(deriveKey(psk, "s2c", salt), Cipher.ENCRYPT_MODE)
        }
        out.write(nonce)
        out.flush()
    }

    /** Throws on a wrong pairing key, because the tag will not verify. */
    fun read(): ByteArray {
        val len = inp.readInt()
        if (len !in 1..MAX_INCOMING) throw IOException("bad length $len")
        val body = ByteArray(len).also { inp.readFully(it) }
        val plain = rx?.run(body) ?: body
        if (plain.isEmpty()) throw IOException("empty message")
        return plain
    }

    /** Only ever called from one writer thread. */
    fun write(body: ByteArray) {
        val sealed = tx?.run(body) ?: body
        // One write, so the length does not travel as its own packet.
        out.write(ByteBuffer.allocate(4 + sealed.size).putInt(sealed.size).put(sealed).array())
        out.flush()
    }

    override fun close() = socket.close()
}

fun deriveKey(psk: ByteArray, label: String, salt: ByteArray): ByteArray =
    Mac.getInstance("HmacSHA256").run {
        init(SecretKeySpec(psk, "HmacSHA256"))
        doFinal(label.toByteArray() + salt)
    }

/** AES-GCM with a counter nonce; the key is unique per connection and direction. */
class Sealer(key: ByteArray, private val mode: Int) {
    private val key = SecretKeySpec(key, "AES")
    private val cipher = Cipher.getInstance("AES/GCM/NoPadding")
    private var counter = 0L

    fun run(data: ByteArray): ByteArray {
        val nonce = ByteBuffer.allocate(12).putInt(0).putLong(counter++).array()
        cipher.init(mode, key, GCMParameterSpec(128, nonce))
        return cipher.doFinal(data)
    }
}
