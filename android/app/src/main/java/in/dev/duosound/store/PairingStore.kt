package `in`.dev.duosound.store

import android.content.Context

data class SavedPairing(
    val host: String,
    val tcpPort: Int,
    val udpPort: Int,
    val certFp: String,
    val serverName: String,
    val deviceId: String,
    val reconnectToken: String,
    val syncDelayMs: Int = 0
) {
    override fun toString(): String =
        "SavedPairing(host=$host, tcpPort=$tcpPort, serverName=$serverName, deviceId=$deviceId, token=[REDACTED])"
}

class PairingStore(context: Context) {
    private val prefs = context.getSharedPreferences("duosound_v2_pairing", Context.MODE_PRIVATE)

    fun save(p: SavedPairing) {
        prefs.edit()
            .putString("host", p.host)
            .putInt("tcp_port", p.tcpPort)
            .putInt("udp_port", p.udpPort)
            .putString("cert_fp", p.certFp)
            .putString("server_name", p.serverName)
            .putString("device_id", p.deviceId)
            .putString("reconnect_token", p.reconnectToken)
            .putInt("sync_delay_ms", p.syncDelayMs)
            .apply()
    }

    fun load(): SavedPairing? {
        val host = prefs.getString("host", null) ?: return null
        val fp = prefs.getString("cert_fp", null) ?: return null
        val devId = prefs.getString("device_id", null) ?: return null
        val token = prefs.getString("reconnect_token", null) ?: return null
        return SavedPairing(
            host = host,
            tcpPort = prefs.getInt("tcp_port", 65530),
            udpPort = prefs.getInt("udp_port", 65531),
            certFp = fp,
            serverName = prefs.getString("server_name", host) ?: host,
            deviceId = devId,
            reconnectToken = token,
            syncDelayMs = prefs.getInt("sync_delay_ms", 0)
        )
    }

    fun saveSyncDelayMs(ms: Int) {
        prefs.edit().putInt("sync_delay_ms", ms.coerceIn(0, 500)).apply()
    }

    fun loadSyncDelayMs(): Int = prefs.getInt("sync_delay_ms", 0).coerceIn(0, 500)

    fun clear() {
        prefs.edit().clear().apply()
    }
}
