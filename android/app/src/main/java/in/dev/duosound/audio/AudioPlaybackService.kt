package `in`.dev.duosound.audio

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioFormat
import android.media.AudioManager
import android.media.AudioTrack
import android.net.wifi.WifiManager
import android.os.Binder
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import androidx.core.app.NotificationCompat
import `in`.dev.duosound.net.ControlClient
import `in`.dev.duosound.net.ControlError
import `in`.dev.duosound.net.DiscoveredServer
import `in`.dev.duosound.net.ServerDiscovery
import `in`.dev.duosound.protocol.Heartbeat
import `in`.dev.duosound.protocol.PacketCodec
import `in`.dev.duosound.protocol.PacketHeader
import `in`.dev.duosound.protocol.Protocol
import `in`.dev.duosound.protocol.ReplayWindow
import `in`.dev.duosound.store.PairingStore
import `in`.dev.duosound.store.SavedPairing
import `in`.dev.duosound.ui.MainActivity
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress
import java.net.SocketTimeoutException
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong

data class StreamStats(
    val connected: Boolean = false,
    val status: String = "Stopped",
    val serverName: String = "",
    val rttMs: Int = 0,
    val jitterMs: Int = 0,
    val bufferMs: Int = 0,
    val lostPackets: Long = 0L,
    val error: String? = null
)

class AudioPlaybackService : Service() {
    inner class LocalBinder : Binder() {
        fun getService(): AudioPlaybackService = this@AudioPlaybackService
    }

    private val binder = LocalBinder()
    private val running = AtomicBoolean(false)
    private val syncDelayMs = AtomicInteger(0)
    private var workerThread: Thread? = null
    private var playThread: Thread? = null
    private var activeSocket: DatagramSocket? = null
    private var activePairing: SavedPairing? = null
    private var activeSessionId: Long = 0L
    private var activeKey: ByteArray? = null
    private val c2sSeq = AtomicLong(0L)
    private val lastServerRxMs = AtomicLong(0L)
    private val latestRttMs = AtomicInteger(0)
    private var wakeLock: PowerManager.WakeLock? = null
    private var wifiLock: WifiManager.WifiLock? = null
    private var audioManager: AudioManager? = null
    private var focusRequest: AudioFocusRequest? = null
    @Volatile private var ducked = false
    @Volatile var statsListener: ((StreamStats) -> Unit)? = null
    @Volatile var currentStats: StreamStats = StreamStats()
        private set

    private var jitterBuffer: JitterBuffer? = null
    private var reconnectDiscovery: ServerDiscovery? = null
    private val discoveredServers = CopyOnWriteArrayList<DiscoveredServer>()
    private val probedCandidates = ConcurrentHashMap<String, Long>()

    override fun onCreate() {
        super.onCreate()
        audioManager = getSystemService(Context.AUDIO_SERVICE) as? AudioManager
        syncDelayMs.set(PairingStore(this).loadSyncDelayMs())
        createNotificationChannel()
    }

    override fun onBind(intent: Intent?): IBinder = binder

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_STOP -> {
                stopStreaming("Stopped")
                stopSelf()
            }
            ACTION_START -> {
                val pairing = PairingStore(this).load()
                if (pairing != null) {
                    startForegroundCompat("Connecting to ${pairing.serverName}...")
                    startStreaming(pairing)
                } else {
                    stopSelf()
                }
            }
        }
        return START_NOT_STICKY
    }

    fun setSyncDelayMs(ms: Int) {
        val clamped = ms.coerceIn(0, 500)
        syncDelayMs.set(clamped)
        PairingStore(this).saveSyncDelayMs(clamped)
        jitterBuffer?.setSyncDelayMs(clamped)
    }

    fun startStreaming(pairing: SavedPairing) {
        stopStreaming("Reconnecting...")
        activePairing = pairing
        syncDelayMs.set(pairing.syncDelayMs.coerceIn(0, 500))
        running.set(true)
        acquireLocks()
        requestAudioFocus()
        startForegroundCompat("Connecting to ${pairing.serverName}...")
        emitStats(StreamStats(connected = false, status = "Connecting...", serverName = pairing.serverName))

        workerThread = Thread({ runSessionLoop(pairing) }, "duosound-stream-ctl").apply { start() }
    }

    fun stopStreaming(reason: String = "Stopped", error: String? = null) {
        running.set(false)
        stopReconnectDiscovery()
        val key = activeKey
        val sid = activeSessionId
        val p = activePairing
        val sock = activeSocket
        if (sock != null && key != null && p != null && !sock.isClosed) {
            Thread {
                runCatching {
                    val hdr = PacketHeader(Protocol.FLAG_DISCONNECT, sid, c2sSeq.getAndIncrement(), 0L)
                    val pkt = PacketCodec.seal(key, Protocol.DIR_C2S, hdr, ByteArray(0))
                    sock.send(DatagramPacket(pkt, pkt.size, InetAddress.getByName(p.host), p.udpPort))
                }
                runCatching { sock.close() }
            }.start()
        } else {
            runCatching { sock?.close() }
        }
        activeSocket = null
        workerThread?.interrupt()
        playThread?.interrupt()
        workerThread = null
        playThread = null
        activeKey = null
        releaseLocks()
        abandonAudioFocus()
        emitStats(
            StreamStats(
                connected = false,
                status = reason,
                serverName = p?.serverName ?: "",
                error = error
            )
        )
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
            stopForeground(STOP_FOREGROUND_REMOVE)
        } else {
            @Suppress("DEPRECATION")
            stopForeground(true)
        }
    }

    private fun startReconnectDiscovery() {
        if (!running.get()) return
        synchronized(this) {
            if (reconnectDiscovery != null || !running.get()) return
            discoveredServers.clear()
            probedCandidates.clear()
            val disc = ServerDiscovery(this) { list ->
                discoveredServers.clear()
                discoveredServers.addAll(list)
            }
            reconnectDiscovery = disc
            disc.start()
        }
    }

    private fun stopReconnectDiscovery() {
        val disc = synchronized(this) {
            val d = reconnectDiscovery
            reconnectDiscovery = null
            d
        }
        disc?.stop()
        discoveredServers.clear()
        probedCandidates.clear()
    }

    private fun findVerifiedMovedServer(current: SavedPairing): SavedPairing? {
        val nowMs = System.currentTimeMillis()
        for (candidate in discoveredServers) {
            if (!running.get()) return null
            if (!isCandidateEligible(candidate, current.host, current.tcpPort, current.certFp)) continue
            val key = "${candidate.host}:${candidate.tcpPort}"
            val lastProbe = probedCandidates[key]
            if (lastProbe != null && nowMs - lastProbe < 10_000L) continue
            probedCandidates[key] = nowMs

            // Never send the reconnect token until TLS peer certificate matches saved fingerprint.
            val info = runCatching {
                ControlClient.fetchInfo(candidate.host, candidate.tcpPort, expectedFp = current.certFp)
            }.getOrNull() ?: continue

            return current.copy(
                host = candidate.host,
                tcpPort = candidate.tcpPort,
                udpPort = info.udpPort,
                serverName = info.name
            )
        }
        return null
    }

    private fun runSessionLoop(pairing: SavedPairing) {
        var currentPairing = pairing
        var failedAttempts = 0
        var backoffMs = 500L
        try {
            while (running.get()) {
                try {
                    emitStats(
                        StreamStats(
                            connected = false,
                            status = if (backoffMs == 500L) "Connecting..." else "Reconnecting...",
                            serverName = currentPairing.serverName
                        )
                    )
                    val rec = ControlClient.reconnect(
                        host = currentPairing.host,
                        port = currentPairing.tcpPort,
                        expectedFp = currentPairing.certFp,
                        deviceId = currentPairing.deviceId,
                        reconnectToken = currentPairing.reconnectToken
                    )
                    failedAttempts = 0
                    backoffMs = 500L
                    stopReconnectDiscovery()
                    streamUdpSession(currentPairing, rec.sessionId, rec.key, rec.udpPort, rec.sampleRate, rec.channels, rec.frameMs)
                } catch (e: ControlError.Revoked) {
                    stopStreaming("Unpaired", e.userMessage)
                    return
                } catch (e: ControlError.CertMismatch) {
                    stopStreaming("Security error", e.userMessage)
                    return
                } catch (e: ControlError) {
                    failedAttempts++
                    emitStats(
                        StreamStats(
                            connected = false,
                            status = if (failedAttempts >= 3) "Searching for laptop..." else "Retrying in ${backoffMs / 1000.0}s...",
                            serverName = currentPairing.serverName,
                            error = e.userMessage
                        )
                    )
                } catch (e: Exception) {
                    failedAttempts++
                    emitStats(
                        StreamStats(
                            connected = false,
                            status = if (failedAttempts >= 3) "Searching for laptop..." else "Reconnecting...",
                            serverName = currentPairing.serverName,
                            error = e.message ?: "Stream interrupted"
                        )
                    )
                }

                if (!running.get()) break
                if (failedAttempts >= 3) {
                    startReconnectDiscovery()
                    val moved = findVerifiedMovedServer(currentPairing)
                    if (moved != null) {
                        currentPairing = moved
                        activePairing = moved
                        PairingStore(this).save(moved)
                        stopReconnectDiscovery()
                        failedAttempts = 0
                        backoffMs = 500L
                        continue
                    }
                }
                try {
                    Thread.sleep(backoffMs)
                } catch (_: InterruptedException) {
                    if (!running.get()) break
                }
                backoffMs = (backoffMs * 2).coerceAtMost(5000L)
            }
        } finally {
            stopReconnectDiscovery()
        }
    }

    private fun streamUdpSession(
        pairing: SavedPairing,
        sessionId: Long,
        key: ByteArray,
        udpPort: Int,
        sampleRate: Int,
        channels: Int,
        frameMs: Int
    ) {
        val serverAddr = InetAddress.getByName(pairing.host)
        val sock = DatagramSocket().apply {
            soTimeout = 500
            receiveBufferSize = 256 * 1024
        }
        activeSocket = sock
        activeSessionId = sessionId
        activeKey = key
        c2sSeq.set(0L)
        lastServerRxMs.set(System.currentTimeMillis())

        val replay = ReplayWindow()
        val jb = JitterBuffer(frameMs = frameMs)
        jb.setSyncDelayMs(syncDelayMs.get())
        jitterBuffer = jb

        val sessionAlive = AtomicBoolean(true)

        val player = Thread({
            var decoder: OpusDecoder? = null
            var track: AudioTrack? = null
            try {
                decoder = OpusDecoder(sampleRate, channels, frameMs)
                track = buildLowLatencyAudioTrack(sampleRate, channels, decoder.framePcmShorts * 2)
                track.play()
                val pcmOut = ShortArray(decoder.framePcmShorts)
                val frameSleepMs = frameMs.toLong()
                var nextTickNs = System.nanoTime()

                while (running.get() && sessionAlive.get()) {
                    when (val item = jb.pop()) {
                        is JitterBuffer.PopResult.Frame -> {
                            val samples = decoder.decode(item.payload, pcmOut, false)
                            if (samples > 0) writePcm(track, pcmOut, samples * channels)
                        }
                        is JitterBuffer.PopResult.Missing -> {
                            val samples = if (item.fecPacket != null) {
                                decoder.decode(item.fecPacket, pcmOut, true)
                            } else {
                                decoder.decodePlc(pcmOut)
                            }
                            if (samples > 0) writePcm(track, pcmOut, samples * channels)
                        }
                        is JitterBuffer.PopResult.Waiting -> {
                            // Brief wait until primed (cuts CPU wakeups)
                            Thread.sleep(2)
                        }
                    }

                    nextTickNs += frameSleepMs * 1_000_000L
                    val remainingNs = nextTickNs - System.nanoTime()
                    if (remainingNs > 500_000L) {
                        Thread.sleep(remainingNs / 1_000_000L, (remainingNs % 1_000_000L).toInt())
                    } else if (remainingNs < -30_000_000L) {
                        nextTickNs = System.nanoTime()
                    }
                }
            } catch (_: InterruptedException) {
            } catch (_: Exception) {
                sessionAlive.set(false)
            } finally {
                runCatching { track?.stop() }
                runCatching { track?.release() }
                runCatching { decoder?.close() }
            }
        }, "duosound-audio-play").apply {
            priority = Thread.MAX_PRIORITY
            start()
        }
        playThread = player

        // Immediately send first authenticated heartbeat so server registers our UDP source port
        sendHeartbeat(sock, serverAddr, udpPort, sessionId, key, jb)
        var lastHbMs = System.currentTimeMillis()

        emitStats(
            StreamStats(
                connected = true,
                status = "Playing",
                serverName = pairing.serverName,
                bufferMs = jb.targetBufferMs
            )
        )
        updateNotification("Playing from ${pairing.serverName}")

        val buf = ByteArray(2048)
        val pkt = DatagramPacket(buf, buf.size)
        try {
            while (running.get() && sessionAlive.get()) {
                val nowMs = System.currentTimeMillis()
                if (nowMs - lastHbMs >= 1000L) {
                    sendHeartbeat(sock, serverAddr, udpPort, sessionId, key, jb)
                    lastHbMs = nowMs
                    val stats = StreamStats(
                        connected = true,
                        status = "Playing",
                        serverName = pairing.serverName,
                        rttMs = latestRttMs.get(),
                        jitterMs = jb.jitterMs,
                        bufferMs = jb.bufferedMs,
                        lostPackets = jb.lostCount
                    )
                    emitStats(stats)
                    updateNotification("Playing · ${stats.rttMs} ms RTT · ${stats.bufferMs} ms buf")
                }

                // Server silence timeout -> force clean reconnect & key rotation
                if (nowMs - lastServerRxMs.get() > 6000L) {
                    break
                }

                try {
                    sock.receive(pkt)
                } catch (_: SocketTimeoutException) {
                    continue
                }

                val dec = PacketCodec.open(key, Protocol.DIR_S2C, pkt.data, pkt.length) ?: continue
                if (dec.header.sessionId != sessionId) continue
                if (!replay.checkAndRecord(dec.header.seq)) continue
                lastServerRxMs.set(System.currentTimeMillis())

                when (dec.header.flags) {
                    Protocol.FLAG_AUDIO -> jb.push(dec.header.seq, dec.payload)
                    Protocol.FLAG_SILENCE -> {
                        jb.markNonAudio(dec.header.seq)
                        // Keepalive keeps session alive; if buffer drained, stay ready for instant re-prime
                        if (jb.currentBufferedFrames == 0) jb.reset()
                    }
                    Protocol.FLAG_HEARTBEAT -> {
                        jb.markNonAudio(dec.header.seq)
                        val hb = Heartbeat.decode(dec.payload)
                        if (hb != null) {
                            val rtt = (System.currentTimeMillis() - hb.clientTsMs).toInt().coerceIn(0, 9999)
                            latestRttMs.set(rtt)
                        }
                    }
                    Protocol.FLAG_DISCONNECT -> break
                }
            }
        } finally {
            sessionAlive.set(false)
            player.interrupt()
            runCatching { sock.close() }
        }
    }

    private fun writePcm(track: AudioTrack, pcm: ShortArray, count: Int) {
        if (ducked) {
            for (i in 0 until count) {
                pcm[i] = (pcm[i] / 3).toShort()
            }
        }
        track.write(pcm, 0, count)
    }

    private fun sendHeartbeat(
        sock: DatagramSocket,
        addr: InetAddress,
        udpPort: Int,
        sessionId: Long,
        key: ByteArray,
        jb: JitterBuffer
    ) {
        runCatching {
            val hb = Heartbeat(
                clientTsMs = System.currentTimeMillis(),
                rxLost = jb.lostCount,
                jitterMs = jb.jitterMs,
                bufferMs = jb.bufferedMs
            )
            val hdr = PacketHeader(
                flags = Protocol.FLAG_HEARTBEAT,
                sessionId = sessionId,
                seq = c2sSeq.getAndIncrement(),
                timestampUs = (System.nanoTime() / 1000L) and 0xFFFFFFFFL
            )
            val wire = PacketCodec.seal(key, Protocol.DIR_C2S, hdr, hb.encode())
            sock.send(DatagramPacket(wire, wire.size, addr, udpPort))
        }
    }

    private fun buildLowLatencyAudioTrack(sampleRate: Int, channels: Int, frameBytes: Int): AudioTrack {
        val chMask = if (channels == 1) AudioFormat.CHANNEL_OUT_MONO else AudioFormat.CHANNEL_OUT_STEREO
        val minBuf = AudioTrack.getMinBufferSize(sampleRate, chMask, AudioFormat.ENCODING_PCM_16BIT)
        val targetBuf = maxOf(minBuf, frameBytes * 3)
        val attrs = AudioAttributes.Builder()
            .setUsage(AudioAttributes.USAGE_MEDIA)
            .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
            .build()
        val format = AudioFormat.Builder()
            .setSampleRate(sampleRate)
            .setChannelMask(chMask)
            .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
            .build()
        val builder = AudioTrack.Builder()
            .setAudioAttributes(attrs)
            .setAudioFormat(format)
            .setBufferSizeInBytes(targetBuf)
            .setTransferMode(AudioTrack.MODE_STREAM)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            builder.setPerformanceMode(AudioTrack.PERFORMANCE_MODE_LOW_LATENCY)
        }
        return builder.build()
    }

    private fun acquireLocks() {
        val pm = getSystemService(Context.POWER_SERVICE) as? PowerManager
        if (wakeLock == null) {
            wakeLock = pm?.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "DuoSound:StreamWakeLock")?.apply {
                setReferenceCounted(false)
            }
        }
        runCatching { wakeLock?.acquire(4 * 60 * 60 * 1000L) }

        val wm = applicationContext.getSystemService(Context.WIFI_SERVICE) as? WifiManager
        if (wifiLock == null) {
            @Suppress("DEPRECATION")
            val mode = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                WifiManager.WIFI_MODE_FULL_LOW_LATENCY
            } else {
                WifiManager.WIFI_MODE_FULL_HIGH_PERF
            }
            wifiLock = wm?.createWifiLock(mode, "DuoSound:LowLatencyWifiLock")?.apply {
                setReferenceCounted(false)
            }
        }
        runCatching { wifiLock?.acquire() }
    }

    private fun releaseLocks() {
        runCatching { if (wakeLock?.isHeld == true) wakeLock?.release() }
        runCatching { if (wifiLock?.isHeld == true) wifiLock?.release() }
    }

    private val focusListener = AudioManager.OnAudioFocusChangeListener { change ->
        when (change) {
            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK -> ducked = true
            AudioManager.AUDIOFOCUS_GAIN -> ducked = false
            AudioManager.AUDIOFOCUS_LOSS -> stopStreaming("Paused (another app took audio)")
        }
    }

    private fun requestAudioFocus() {
        val am = audioManager ?: return
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            val req = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
                .setAudioAttributes(
                    AudioAttributes.Builder()
                        .setUsage(AudioAttributes.USAGE_MEDIA)
                        .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                        .build()
                )
                .setOnAudioFocusChangeListener(focusListener)
                .build()
            focusRequest = req
            am.requestAudioFocus(req)
        } else {
            @Suppress("DEPRECATION")
            am.requestAudioFocus(focusListener, AudioManager.STREAM_MUSIC, AudioManager.AUDIOFOCUS_GAIN)
        }
    }

    private fun abandonAudioFocus() {
        val am = audioManager ?: return
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            focusRequest?.let { am.abandonAudioFocusRequest(it) }
        } else {
            @Suppress("DEPRECATION")
            am.abandonAudioFocus(focusListener)
        }
    }

    private fun emitStats(s: StreamStats) {
        currentStats = s
        statsListener?.invoke(s)
    }

    private fun createNotificationChannel() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            val ch = NotificationChannel(
                CHANNEL_ID,
                "DuoSound Playback",
                NotificationManager.IMPORTANCE_LOW
            ).apply {
                description = "Keeps laptop audio playing with the screen off"
            }
            (getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager).createNotificationChannel(ch)
        }
    }

    private fun buildNotification(text: String): Notification {
        val openIntent = PendingIntent.getActivity(
            this,
            0,
            Intent(this, MainActivity::class.java),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
        )
        val stopIntent = PendingIntent.getService(
            this,
            1,
            Intent(this, AudioPlaybackService::class.java).setAction(ACTION_STOP),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
        )
        return NotificationCompat.Builder(this, CHANNEL_ID)
            .setContentTitle("DuoSound")
            .setContentText(text)
            .setSmallIcon(android.R.drawable.ic_lock_silent_mode_off)
            .setOngoing(true)
            .setContentIntent(openIntent)
            .addAction(android.R.drawable.ic_media_pause, "Stop", stopIntent)
            .build()
    }

    private fun startForegroundCompat(text: String) {
        val n = buildNotification(text)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            startForeground(NOTIF_ID, n, ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK)
        } else {
            startForeground(NOTIF_ID, n)
        }
    }

    private fun updateNotification(text: String) {
        val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        nm.notify(NOTIF_ID, buildNotification(text))
    }

    override fun onDestroy() {
        stopStreaming("Stopped")
        super.onDestroy()
    }

    companion object {
        const val CHANNEL_ID = "duosound_playback"
        const val NOTIF_ID = 2001
        const val ACTION_START = "in.dev.duosound.START"
        const val ACTION_STOP = "in.dev.duosound.STOP"

        internal fun isCandidateEligible(
            candidate: DiscoveredServer,
            currentHost: String,
            currentPort: Int,
            expectedFp: String
        ): Boolean {
            if (candidate.host == currentHost && candidate.tcpPort == currentPort) return false
            if (candidate.certFp.isNotEmpty() && candidate.certFp != expectedFp) return false
            return true
        }
    }
}
