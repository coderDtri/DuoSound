package `in`.dev.duosound.audio

/**
 * JNI wrapper around official libopus 1.5.2 compiled with NDK r28+ and 16 KB ELF page alignment.
 * Provides packet-by-packet 10/20 ms decoding, PLC, and in-band FEC on API 24..36.
 */
class OpusDecoder(
    val sampleRate: Int = 48_000,
    val channels: Int = 2,
    val frameMs: Int = 10
) : AutoCloseable {
    private var handle: Long = 0

    init {
        handle = nativeCreate(sampleRate, channels, frameMs)
        check(handle != 0L) { "Failed to initialize native libopus decoder" }
    }

    val frameSamplesPerChannel: Int = (sampleRate * frameMs) / 1000
    val framePcmShorts: Int = frameSamplesPerChannel * channels

    fun decode(packet: ByteArray, pcmOut: ShortArray, decodeFec: Boolean = false): Int {
        check(handle != 0L) { "OpusDecoder closed" }
        return nativeDecode(handle, packet, 0, packet.size, pcmOut, decodeFec)
    }

    fun decodePlc(pcmOut: ShortArray): Int {
        check(handle != 0L) { "OpusDecoder closed" }
        return nativeDecode(handle, null, 0, 0, pcmOut, false)
    }

    fun reset() {
        if (handle != 0L) nativeReset(handle)
    }

    override fun close() {
        val h = handle
        handle = 0
        if (h != 0L) nativeDestroy(h)
    }

    private external fun nativeCreate(sampleRate: Int, channels: Int, frameMs: Int): Long
    private external fun nativeDecode(
        handle: Long,
        packet: ByteArray?,
        offset: Int,
        length: Int,
        pcmOut: ShortArray,
        decodeFec: Boolean
    ): Int
    private external fun nativeReset(handle: Long)
    private external fun nativeDestroy(handle: Long)

    companion object {
        init {
            System.loadLibrary("duosound_opus")
        }
    }
}
