package `in`.dev.duosound

import `in`.dev.duosound.audio.JitterBuffer
import `in`.dev.duosound.net.ControlClient
import `in`.dev.duosound.net.ControlError
import `in`.dev.duosound.protocol.Heartbeat
import `in`.dev.duosound.protocol.PacketCodec
import `in`.dev.duosound.protocol.PacketHeader
import `in`.dev.duosound.protocol.Protocol
import `in`.dev.duosound.protocol.QrPairingInfo
import `in`.dev.duosound.protocol.ReplayWindow
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.net.SocketTimeoutException

class ProtocolAndJitterTest {

    @Test
    fun aeadRoundTripAndTamperRejection() {
        val key = ByteArray(32) { (it * 7 + 3).toByte() }
        val hdr = PacketHeader(Protocol.FLAG_AUDIO, 0x12345678L, 42L, 99999L)
        val payload = byteArrayOf(1, 2, 3, 4, 5, 6, 7, 8)

        val wire = PacketCodec.seal(key, Protocol.DIR_S2C, hdr, payload)
        val opened = PacketCodec.open(key, Protocol.DIR_S2C, wire)
        assertNotNull(opened)
        assertEquals(hdr, opened!!.header)
        assertArrayEquals(payload, opened.payload)

        // Wrong direction must fail authentication
        assertNull(PacketCodec.open(key, Protocol.DIR_C2S, wire))

        // Tamper AAD header byte must fail
        val badHeader = wire.copyOf()
        badHeader[10] = (badHeader[10].toInt() xor 0xFF).toByte()
        assertNull(PacketCodec.open(key, Protocol.DIR_S2C, badHeader))

        // Tamper payload byte must fail
        val badPayload = wire.copyOf()
        badPayload[18] = (badPayload[18].toInt() xor 0x01).toByte()
        assertNull(PacketCodec.open(key, Protocol.DIR_S2C, badPayload))

        // Wrong magic must fail
        val badMagic = wire.copyOf()
        badMagic[0] = 'X'.code.toByte()
        assertNull(PacketCodec.open(key, Protocol.DIR_S2C, badMagic))
    }

    @Test
    fun replayWindowHandlesOrderDuplicatesAndOldPackets() {
        val w = ReplayWindow()
        assertTrue(w.checkAndRecord(10))
        assertFalse(w.checkAndRecord(10)) // dup
        assertTrue(w.checkAndRecord(12))
        assertTrue(w.checkAndRecord(11))  // minor reorder allowed
        assertFalse(w.checkAndRecord(11)) // dup of reordered
        assertTrue(w.checkAndRecord(100)) // big jump
        assertFalse(w.checkAndRecord(36)) // 64 behind head -> rejected
        assertTrue(w.checkAndRecord(37))  // 63 behind head -> accepted
    }

    @Test
    fun heartbeatRoundTrip() {
        val hb = Heartbeat(clientTsMs = 1234567890123L, rxLost = 7L, jitterMs = 12, bufferMs = 35)
        val decoded = Heartbeat.decode(hb.encode())
        assertEquals(hb, decoded)
        assertNull(Heartbeat.decode(byteArrayOf(1, 2, 3)))
    }

    @Test
    fun qrUriParsing() {
        val validFp = "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789abcdef_"
        val uri = "duosound://pair?v=2&host=10.221.154.79&port=65530&udp=65531&code=ab23cd&fp=$validFp"
        val info = QrPairingInfo.parse(uri)
        assertNotNull(info)
        assertEquals("10.221.154.79", info!!.host)
        assertEquals(65530, info.tcpPort)
        assertEquals(65531, info.udpPort)
        assertEquals("AB23CD", info.code)
        assertEquals(validFp, info.certFp)

        assertNull(QrPairingInfo.parse("http://10.221.154.79:65530"))
        assertNull(QrPairingInfo.parse("duosound://pair?v=1&host=1.2.3.4&code=ABCDEF&fp=$validFp"))
        assertNull(QrPairingInfo.parse("duosound://pair?v=2&host=1.2.3.4&code=ABCDEF&fp=short"))
        assertNull(QrPairingInfo.parse("duosound://pair?v=2&host=1.2.3.4&code=AB01CD&fp=$validFp"))
    }

    @Test
    fun jitterBufferReordersDetectsLossAndAppliesSyncDelay() {
        val jb = JitterBuffer(frameMs = 10, minTargetMs = 30)
        assertTrue(jb.pop() is JitterBuffer.PopResult.Waiting)

        jb.push(0, byteArrayOf(0), 10_000_000L)
        jb.push(2, byteArrayOf(2), 30_000_000L)
        jb.push(1, byteArrayOf(1), 40_000_000L) // out of order arrives before prime

        val p0 = jb.pop() as JitterBuffer.PopResult.Frame
        val p1 = jb.pop() as JitterBuffer.PopResult.Frame
        val p2 = jb.pop() as JitterBuffer.PopResult.Frame
        assertEquals(0L, p0.seq)
        assertEquals(1L, p1.seq)
        assertEquals(2L, p2.seq)

        // Skip seq 3, deliver seq 4 -> Missing(3, fec=seq4)
        jb.push(4, byteArrayOf(4), 60_000_000L)
        val miss = jb.pop() as JitterBuffer.PopResult.Missing
        assertEquals(3L, miss.seq)
        assertNotNull(miss.fecPacket)
        assertEquals(1L, jb.lostCount)

        jb.setSyncDelayMs(150)
        assertTrue(jb.targetBufferMs >= 180)
    }

    @Test
    fun jitterBufferAutoSyncTrimsDriftBacklog() {
        val jb = JitterBuffer(frameMs = 20, minTargetMs = 20, maxTargetMs = 100)
        // Flood 10 frames (200 ms) into a 20 ms target buffer -> auto-sync must trim excess drift
        for (i in 0L until 10L) {
            jb.push(i, byteArrayOf(i.toByte()), (i + 1) * 20_000_000L)
        }
        assertTrue("expected auto-sync trim, buffered=${jb.currentBufferedFrames}", jb.currentBufferedFrames <= 5)
        assertTrue("expected autoSyncResyncs >= 1", jb.autoSyncResyncs >= 1L)
    }

    @Test
    fun timeoutErrorExplainsFirewallAndHotspotIsolation() {
        val err = ControlClient.mapNetworkException("10.221.154.79", 65530, SocketTimeoutException("5000ms"))
        assertTrue(err is ControlError.Timeout)
        assertTrue(err.userMessage.contains("Fix Firewall"))
        assertTrue(err.userMessage.contains("isolation"))
    }
}
