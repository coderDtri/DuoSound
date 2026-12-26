package `in`.dev.duosound.net

import android.content.Context
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.net.wifi.WifiManager
import `in`.dev.duosound.protocol.Protocol
import org.json.JSONObject
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetSocketAddress
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicBoolean

data class DiscoveredServer(
    val name: String,
    val host: String,
    val tcpPort: Int,
    val udpPort: Int,
    val certFp: String,
    val source: String,
    val lastSeenMs: Long = System.currentTimeMillis()
)

/**
 * Discovers DuoSound v2 servers via BOTH:
 * 1) Android NSD (mDNS `_duosound._tcp.`)
 * 2) UDP broadcast beacon listener on port 65532 (works even when mobile hotspots drop mDNS multicast)
 */
class ServerDiscovery(
    context: Context,
    private val onUpdate: (List<DiscoveredServer>) -> Unit
) {
    private val appContext = context.applicationContext
    private val nsdManager = appContext.getSystemService(Context.NSD_SERVICE) as? NsdManager
    private val wifiManager = appContext.getSystemService(Context.WIFI_SERVICE) as? WifiManager
    private val found = ConcurrentHashMap<String, DiscoveredServer>()
    private val running = AtomicBoolean(false)
    private var beaconThread: Thread? = null
    private var beaconSocket: DatagramSocket? = null
    private var multicastLock: WifiManager.MulticastLock? = null

    private val discoveryListener = object : NsdManager.DiscoveryListener {
        override fun onDiscoveryStarted(regType: String) {}
        override fun onServiceFound(service: NsdServiceInfo) {
            if (!running.get()) return
            runCatching {
                @Suppress("DEPRECATION")
                nsdManager?.resolveService(service, object : NsdManager.ResolveListener {
                    override fun onResolveFailed(info: NsdServiceInfo, errorCode: Int) {}
                    override fun onServiceResolved(info: NsdServiceInfo) {
                        val host = info.host?.hostAddress ?: return
                        if (host.contains(':')) return // Prefer IPv4 on LAN
                        val port = info.port.takeIf { it in 1..65535 } ?: Protocol.DEFAULT_TCP_PORT
                        val name = info.attributes["name"]?.let { String(it, Charsets.UTF_8) } ?: info.serviceName
                        val udpPort = info.attributes["udp"]?.let { String(it, Charsets.UTF_8).toIntOrNull() }
                            ?: Protocol.DEFAULT_UDP_PORT
                        upsert(DiscoveredServer(name, host, port, udpPort, "", "mDNS"))
                    }
                })
            }
        }
        override fun onServiceLost(service: NsdServiceInfo) {}
        override fun onDiscoveryStopped(serviceType: String) {}
        override fun onStartDiscoveryFailed(serviceType: String, errorCode: Int) {}
        override fun onStopDiscoveryFailed(serviceType: String, errorCode: Int) {}
    }

    private fun upsert(server: DiscoveredServer) {
        val key = "${server.host}:${server.tcpPort}"
        val existing = found[key]
        val merged = if (existing != null && server.certFp.isEmpty() && existing.certFp.isNotEmpty()) {
            server.copy(certFp = existing.certFp, source = "${existing.source}+${server.source}")
        } else {
            server
        }
        found[key] = merged
        val now = System.currentTimeMillis()
        found.entries.removeIf { now - it.value.lastSeenMs > 12_000L }
        onUpdate(found.values.sortedBy { it.name })
    }

    fun start() {
        if (!running.compareAndSet(false, true)) return
        multicastLock = wifiManager?.createMulticastLock("duosound-mdns")?.apply {
            setReferenceCounted(false)
            runCatching { acquire() }
        }
        runCatching {
            nsdManager?.discoverServices("_duosound._tcp.", NsdManager.PROTOCOL_DNS_SD, discoveryListener)
        }
        beaconThread = Thread({
            try {
                val sock = DatagramSocket(null).apply {
                    reuseAddress = true
                    bind(InetSocketAddress(Protocol.DEFAULT_BEACON_PORT))
                    soTimeout = 1000
                }
                beaconSocket = sock
                val buf = ByteArray(1024)
                val pkt = DatagramPacket(buf, buf.size)
                while (running.get()) {
                    try {
                        sock.receive(pkt)
                        val text = String(pkt.data, pkt.offset, pkt.length, Charsets.UTF_8)
                        val j = JSONObject(text)
                        if (j.optInt("v", 0) != 2) continue
                        val host = j.optString("host").takeIf { it.isNotBlank() }
                            ?: pkt.address?.hostAddress
                            ?: continue
                        val port = j.optInt("port", Protocol.DEFAULT_TCP_PORT)
                        val udpPort = j.optInt("udp_port", Protocol.DEFAULT_UDP_PORT)
                        val name = j.optString("name", host)
                        val fp = j.optString("cert_fp", "")
                        upsert(DiscoveredServer(name, host, port, udpPort, fp, "Beacon"))
                    } catch (_: java.net.SocketTimeoutException) {
                        val now = System.currentTimeMillis()
                        if (found.entries.removeIf { now - it.value.lastSeenMs > 12_000L }) {
                            onUpdate(found.values.sortedBy { it.name })
                        }
                    } catch (_: Exception) {
                        // Ignore malformed beacons
                    }
                }
            } catch (_: Exception) {
                // Port unavailable; mDNS remains active
            }
        }, "duosound-beacon-rx").apply { start() }
    }

    fun stop() {
        if (!running.compareAndSet(true, false)) return
        runCatching { nsdManager?.stopServiceDiscovery(discoveryListener) }
        runCatching { beaconSocket?.close() }
        beaconSocket = null
        beaconThread?.interrupt()
        beaconThread = null
        runCatching {
            if (multicastLock?.isHeld == true) multicastLock?.release()
        }
        multicastLock = null
    }
}
