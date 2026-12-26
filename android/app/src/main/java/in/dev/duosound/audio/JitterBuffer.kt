package `in`.dev.duosound.audio

import java.util.TreeSet
import kotlin.math.abs

/**
 * Adaptive sequence-ordered jitter buffer for real-time 10/20 ms Opus frames.
 * Handles Wi-Fi packet jitter, minor reordering, packet loss (PLC / in-band FEC),
 * and user-configurable per-device sync delay (0–500 ms).
 */
class JitterBuffer(
    private val frameMs: Int = 20,
    private val minTargetMs: Int = 20,
    private val maxTargetMs: Int = 100,
    private val maxCapacityFrames: Int = 60
) {
    sealed class PopResult {
        data class Frame(val seq: Long, val payload: ByteArray) : PopResult()
        data class Missing(val seq: Long, val fecPacket: ByteArray?) : PopResult()
        data object Waiting : PopResult()
    }

    private val packets = HashMap<Long, ByteArray>(maxCapacityFrames)
    private val nonAudioSeqs = TreeSet<Long>()
    private val maxNonAudioSeqs = (maxCapacityFrames * 4).coerceAtLeast(64)
    private var nextPlaySeq: Long = -1L
    private var primed = false
    private var syncDelayMs: Int = 0
    private var smoothedJitterMs: Double = 0.0
    private var lastArrivalNs: Long = 0L
    private var consecutiveLate = 0
    private var cleanFrames = 0

    var lostCount: Long = 0L
        private set
    var lateDroppedCount: Long = 0L
        private set
    var duplicateCount: Long = 0L
        private set

    val targetBufferMs: Int
        get() {
            val adaptive = (minTargetMs + (smoothedJitterMs * 2.5)).toInt().coerceIn(minTargetMs, maxTargetMs)
            return (adaptive + syncDelayMs).coerceAtMost(maxCapacityFrames * frameMs)
        }

    val currentBufferedFrames: Int
        @Synchronized get() = packets.size

    val jitterMs: Int
        @Synchronized get() = smoothedJitterMs.toInt().coerceIn(0, 999)

    val bufferedMs: Int
        @Synchronized get() = packets.size * frameMs

    @Synchronized
    fun setSyncDelayMs(ms: Int) {
        syncDelayMs = ms.coerceIn(0, 500)
    }

    @Synchronized
    fun reset() {
        packets.clear()
        nonAudioSeqs.clear()
        nextPlaySeq = -1L
        primed = false
        smoothedJitterMs = 0.0
        lastArrivalNs = 0L
        consecutiveLate = 0
        cleanFrames = 0
    }

    /**
     * Marks a sequence number that carried non-audio traffic (heartbeat reply or silence)
     * so the buffer steps over it without counting packet loss or altering jitter estimates.
     */
    @Synchronized
    fun markNonAudio(seq: Long) {
        if (primed && seq < nextPlaySeq) return
        nonAudioSeqs.add(seq)
        while (nonAudioSeqs.size > maxNonAudioSeqs) {
            nonAudioSeqs.pollFirst()
        }
    }

    internal val nonAudioMarkerCount: Int
        @Synchronized get() = nonAudioSeqs.size

    var autoSyncResyncs: Long = 0L
        private set

    @Synchronized
    fun push(seq: Long, payload: ByteArray, arrivalNs: Long = System.nanoTime()): Boolean {
        if (lastArrivalNs > 0L) {
            val deltaMs = (arrivalNs - lastArrivalNs) / 1_000_000.0
            val deviation = abs(deltaMs - frameMs.toDouble()).coerceAtMost(80.0)
            smoothedJitterMs = smoothedJitterMs * 0.9 + deviation * 0.1
        }
        lastArrivalNs = arrivalNs

        if (nextPlaySeq < 0L) {
            nextPlaySeq = seq
        }
        if (primed && seq < nextPlaySeq) {
            lateDroppedCount++
            consecutiveLate++
            return false
        }
        if (packets.containsKey(seq)) {
            duplicateCount++
            return false
        }

        packets[seq] = payload
        // Auto-sync ceiling: trim excess backlog immediately so delay never drifts upward
        val targetFrames = (targetBufferMs / frameMs).coerceAtLeast(1)
        val hardMax = (targetFrames + 3).coerceIn(4, maxCapacityFrames)
        if (packets.size > hardMax) {
            while (packets.size > targetFrames + 1) {
                packets.remove(nextPlaySeq)
                nonAudioSeqs.remove(nextPlaySeq)
                nextPlaySeq++
            }
            nonAudioSeqs.headSet(nextPlaySeq).clear()
            autoSyncResyncs++
        }
        return true
    }

    @Synchronized
    fun pop(): PopResult {
        val targetFrames = (targetBufferMs / frameMs).coerceAtLeast(1)
        if (!primed) {
            if (packets.size < targetFrames) {
                return PopResult.Waiting
            }
            // Start at the oldest buffered packet so we respect the target depth
            nextPlaySeq = packets.keys.minOrNull() ?: nextPlaySeq
            nonAudioSeqs.headSet(nextPlaySeq).clear()
            primed = true
        }

        while (nonAudioSeqs.remove(nextPlaySeq)) {
            nextPlaySeq++
        }

        val pkt = packets.remove(nextPlaySeq)
        if (pkt != null) {
            val result = PopResult.Frame(nextPlaySeq, pkt)
            nextPlaySeq++
            cleanFrames++
            if (cleanFrames >= 200) {
                consecutiveLate = 0
                cleanFrames = 0
            }
            return result
        }

        // If buffer ran completely empty, re-prime cleanly on next burst
        if (packets.isEmpty()) {
            primed = false
            return PopResult.Waiting
        }

        // Missing packet inside active window: offer next packet for Opus in-band FEC if present
        val missingSeq = nextPlaySeq
        val nextPkt = packets[missingSeq + 1]
        nextPlaySeq++
        lostCount++
        return PopResult.Missing(missingSeq, nextPkt)
    }
}
