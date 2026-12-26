package `in`.dev.duosound.protocol

import org.bouncycastle.crypto.modes.ChaCha20Poly1305
import org.bouncycastle.crypto.params.AEADParameters
import org.bouncycastle.crypto.params.KeyParameter
import java.nio.ByteBuffer
import java.nio.ByteOrder

object Protocol {
    val MAGIC = byteArrayOf('D'.code.toByte(), 'S'.code.toByte())
    const val VERSION: Byte = 0x02
    const val HEADER_LEN = 16
    const val TAG_LEN = 16
    const val KEY_LEN = 32
    const val NONCE_LEN = 12

    const val FLAG_AUDIO: Byte = 0x01
    const val FLAG_SILENCE: Byte = 0x02
    const val FLAG_HEARTBEAT: Byte = 0x03
    const val FLAG_DISCONNECT: Byte = 0x04

    const val DIR_S2C: Byte = 0x01
    const val DIR_C2S: Byte = 0x02

    const val DEFAULT_TCP_PORT = 65530
    const val DEFAULT_UDP_PORT = 65531
    const val DEFAULT_BEACON_PORT = 65532

    const val SAMPLE_RATE = 48_000
    const val CHANNELS = 2
}

data class PacketHeader(
    val flags: Byte,
    val sessionId: Long, // uint32 stored in Long
    val seq: Long,       // uint32 stored in Long
    val timestampUs: Long // uint32 stored in Long
) {
    fun encode(): ByteArray {
        val buf = ByteBuffer.allocate(Protocol.HEADER_LEN).order(ByteOrder.BIG_ENDIAN)
        buf.put(Protocol.MAGIC[0])
        buf.put(Protocol.MAGIC[1])
        buf.put(Protocol.VERSION)
        buf.put(flags)
        buf.putInt(sessionId.toInt())
        buf.putInt(seq.toInt())
        buf.putInt(timestampUs.toInt())
        return buf.array()
    }

    companion object {
        fun decode(bytes: ByteArray, offset: Int = 0): PacketHeader? {
            if (bytes.size - offset < Protocol.HEADER_LEN) return null
            if (bytes[offset] != Protocol.MAGIC[0] || bytes[offset + 1] != Protocol.MAGIC[1]) return null
            if (bytes[offset + 2] != Protocol.VERSION) return null
            val buf = ByteBuffer.wrap(bytes, offset + 4, 12).order(ByteOrder.BIG_ENDIAN)
            val flags = bytes[offset + 3]
            val sessionId = buf.int.toLong() and 0xFFFFFFFFL
            val seq = buf.int.toLong() and 0xFFFFFFFFL
            val ts = buf.int.toLong() and 0xFFFFFFFFL
            return PacketHeader(flags, sessionId, seq, ts)
        }
    }
}

data class Heartbeat(
    val clientTsMs: Long,
    val rxLost: Long,
    val jitterMs: Int,
    val bufferMs: Int
) {
    fun encode(): ByteArray {
        val buf = ByteBuffer.allocate(16).order(ByteOrder.BIG_ENDIAN)
        buf.putLong(clientTsMs)
        buf.putInt(rxLost.toInt())
        buf.putShort(jitterMs.coerceIn(0, 65535).toShort())
        buf.putShort(bufferMs.coerceIn(0, 65535).toShort())
        return buf.array()
    }

    companion object {
        fun decode(bytes: ByteArray): Heartbeat? {
            if (bytes.size != 16) return null
            val buf = ByteBuffer.wrap(bytes).order(ByteOrder.BIG_ENDIAN)
            return Heartbeat(
                clientTsMs = buf.long,
                rxLost = buf.int.toLong() and 0xFFFFFFFFL,
                jitterMs = buf.short.toInt() and 0xFFFF,
                bufferMs = buf.short.toInt() and 0xFFFF
            )
        }
    }
}

data class DecryptedPacket(
    val header: PacketHeader,
    val payload: ByteArray
)

/**
 * ChaCha20-Poly1305 AEAD packet codec using BouncyCastle so it works identically
 * across Android API 24..36 (no javax.crypto ChaCha20 API 28+ limitation).
 */
object PacketCodec {
    fun buildNonce(direction: Byte, seq: Long): ByteArray {
        val nonce = ByteArray(Protocol.NONCE_LEN)
        nonce[0] = direction
        val seqLong = seq and 0xFFFFFFFFL
        for (i in 0 until 8) {
            nonce[4 + i] = ((seqLong ushr (56 - i * 8)) and 0xFFL).toByte()
        }
        return nonce
    }

    fun seal(key: ByteArray, direction: Byte, header: PacketHeader, payload: ByteArray): ByteArray {
        require(key.size == Protocol.KEY_LEN) { "Invalid key length" }
        val aad = header.encode()
        val nonce = buildNonce(direction, header.seq)
        val cipher = ChaCha20Poly1305()
        cipher.init(true, AEADParameters(KeyParameter(key), Protocol.TAG_LEN * 8, nonce, aad))
        val out = ByteArray(Protocol.HEADER_LEN + cipher.getOutputSize(payload.size))
        System.arraycopy(aad, 0, out, 0, Protocol.HEADER_LEN)
        var written = cipher.processBytes(payload, 0, payload.size, out, Protocol.HEADER_LEN)
        written += cipher.doFinal(out, Protocol.HEADER_LEN + written)
        return out.copyOf(Protocol.HEADER_LEN + written)
    }

    fun open(key: ByteArray, direction: Byte, datagram: ByteArray, length: Int = datagram.size): DecryptedPacket? {
        if (key.size != Protocol.KEY_LEN) return null
        if (length > datagram.size || length < Protocol.HEADER_LEN + Protocol.TAG_LEN) return null
        val header = PacketHeader.decode(datagram, 0) ?: return null
        val aad = datagram.copyOfRange(0, Protocol.HEADER_LEN)
        val nonce = buildNonce(direction, header.seq)
        return try {
            val cipher = ChaCha20Poly1305()
            cipher.init(false, AEADParameters(KeyParameter(key), Protocol.TAG_LEN * 8, nonce, aad))
            val ctLen = length - Protocol.HEADER_LEN
            val plain = ByteArray(cipher.getOutputSize(ctLen))
            var written = cipher.processBytes(datagram, Protocol.HEADER_LEN, ctLen, plain, 0)
            written += cipher.doFinal(plain, written)
            DecryptedPacket(header, plain.copyOf(written))
        } catch (_: Exception) {
            null
        }
    }
}

/**
 * 64-bit sliding replay window rejecting duplicate packets and packets more than 63 behind head.
 */
class ReplayWindow {
    private var initialized = false
    private var head: Long = 0
    private var bitmap: Long = 0 // bit 0 = head, bit k = head - k

    fun checkAndRecord(seq: Long): Boolean {
        val s = seq and 0xFFFFFFFFL
        if (!initialized) {
            initialized = true
            head = s
            bitmap = 1L
            return true
        }
        return if (s > head) {
            val diff = s - head
            bitmap = if (diff >= 64L) {
                1L
            } else {
                (bitmap shl diff.toInt()) or 1L
            }
            head = s
            true
        } else {
            val diff = head - s
            if (diff >= 64L) return false
            val mask = 1L shl diff.toInt()
            if ((bitmap and mask) != 0L) return false
            bitmap = bitmap or mask
            true
        }
    }

    fun reset() {
        initialized = false
        head = 0
        bitmap = 0
    }
}

data class QrPairingInfo(
    val host: String,
    val tcpPort: Int,
    val udpPort: Int,
    val code: String,
    val certFp: String
) {
    companion object {
        private val CODE_REGEX = Regex("^[ABCDEFGHJKLMNPQRSTUVWXYZ23456789]{6}$")
        private val HOST_REGEX = Regex("^[A-Za-z0-9._:\\[\\]-]{1,253}$")
        private val FP_REGEX = Regex("^[A-Za-z0-9_-]{43}$")

        fun parse(uri: String): QrPairingInfo? {
            if (!uri.startsWith("duosound://pair?")) return null
            val query = uri.substringAfter("duosound://pair?", "")
            if (query.isEmpty() || query.length > 1024) return null
            val params = mutableMapOf<String, String>()
            for (part in query.split('&')) {
                val idx = part.indexOf('=')
                if (idx <= 0) continue
                val k = part.substring(0, idx)
                val v = try {
                    java.net.URLDecoder.decode(part.substring(idx + 1), "UTF-8")
                } catch (_: IllegalArgumentException) {
                    return null
                }
                params[k] = v
            }
            if (params["v"] != "2") return null
            val host = params["host"]?.takeIf { HOST_REGEX.matches(it) } ?: return null
            val tcpPort = params["port"]?.toIntOrNull()?.takeIf { it in 1..65535 } ?: Protocol.DEFAULT_TCP_PORT
            val udpPort = params["udp"]?.toIntOrNull()?.takeIf { it in 1..65535 } ?: Protocol.DEFAULT_UDP_PORT
            val code = params["code"]?.trim()?.uppercase()?.takeIf { CODE_REGEX.matches(it) } ?: return null
            val fp = params["fp"]?.takeIf { FP_REGEX.matches(it) } ?: return null
            return QrPairingInfo(host, tcpPort, udpPort, code, fp)
        }
    }
}
