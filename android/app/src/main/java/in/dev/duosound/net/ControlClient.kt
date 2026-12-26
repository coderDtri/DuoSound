package `in`.dev.duosound.net

import android.util.Base64
import org.json.JSONObject
import java.io.BufferedReader
import java.io.InputStreamReader
import java.net.ConnectException
import java.net.InetSocketAddress
import java.net.SocketTimeoutException
import java.net.URL
import java.net.UnknownHostException
import java.security.MessageDigest
import java.security.SecureRandom
import java.security.cert.CertificateException
import java.security.cert.X509Certificate
import javax.net.ssl.HostnameVerifier
import javax.net.ssl.HttpsURLConnection
import javax.net.ssl.SSLContext
import javax.net.ssl.SSLHandshakeException
import javax.net.ssl.X509TrustManager

data class ServerInfo(
    val version: Int,
    val name: String,
    val udpPort: Int,
    val certFp: String,
    val clients: Int,
    val maxClients: Int
)

data class PairResult(
    val deviceId: String,
    val reconnectToken: String,
    val sessionId: Long,
    val key: ByteArray,
    val udpPort: Int,
    val sampleRate: Int,
    val channels: Int,
    val frameMs: Int
) {
    override fun toString(): String =
        "PairResult(deviceId=$deviceId, sessionId=$sessionId, udpPort=$udpPort, token=[REDACTED], key=[REDACTED])"
}

data class ReconnectResult(
    val sessionId: Long,
    val key: ByteArray,
    val udpPort: Int,
    val sampleRate: Int,
    val channels: Int,
    val frameMs: Int
) {
    override fun toString(): String =
        "ReconnectResult(sessionId=$sessionId, udpPort=$udpPort, key=[REDACTED])"
}

sealed class ControlError(val userMessage: String) : Exception(userMessage) {
    class Timeout(host: String, port: Int) : ControlError(
        "Timed out reaching $host:$port. Check: (1) same Wi-Fi hotspot as laptop, (2) click 'Fix Firewall' in DuoSound tray on laptop, (3) hotspot client/AP isolation is OFF."
    )
    class Refused(host: String, port: Int) : ControlError(
        "Connection refused at $host:$port. Make sure DuoSound is started on the laptop and you picked the real Wi-Fi IP (not a virtual/WSL IP)."
    )
    class CertMismatch : ControlError(
        "Security check failed: server certificate changed. Re-scan the QR code on the laptop."
    )
    class WrongCode : ControlError("Wrong pairing code. Check the 6-character code on your laptop.")
    class PairingLocked : ControlError("Pairing is locked on the laptop. Unlock pairing on the laptop and try again.")
    class RateLimited(retryAfterSec: Int) : ControlError(
        "Too many wrong attempts. Wait ${retryAfterSec}s before trying again."
    )
    class Revoked : ControlError("This device was removed on the laptop. Scan the QR code again to re-pair.")
    class ServerFull : ControlError("Laptop has reached the maximum number of connected devices.")
    class Network(detail: String) : ControlError("Network error: $detail")
}

object ControlClient {
    private const val CONNECT_TIMEOUT_MS = 3500
    private const val READ_TIMEOUT_MS = 5000

    fun certFingerprintBase64Url(cert: X509Certificate): String {
        val digest = MessageDigest.getInstance("SHA-256").digest(cert.encoded)
        return Base64.encodeToString(digest, Base64.URL_SAFE or Base64.NO_PADDING or Base64.NO_WRAP)
    }

    fun shortFingerprint(fp: String): String =
        if (fp.length >= 12) "${fp.take(6)}-${fp.substring(6, 12)}" else fp

    private fun buildPinnedSslContext(expectedFp: String?): Pair<SSLContext, Array<String?>> {
        val observedFp = arrayOf<String?>(null)
        val tm = object : X509TrustManager {
            override fun checkClientTrusted(chain: Array<out X509Certificate>, authType: String) {}
            override fun checkServerTrusted(chain: Array<out X509Certificate>, authType: String) {
                if (chain.isEmpty()) throw CertificateException("Empty server certificate chain")
                val fp = certFingerprintBase64Url(chain[0])
                observedFp[0] = fp
                if (expectedFp != null && !constantTimeEquals(fp, expectedFp)) {
                    throw CertificateException("Certificate fingerprint mismatch")
                }
            }
            override fun getAcceptedIssuers(): Array<X509Certificate> = emptyArray()
        }
        val ctx = SSLContext.getInstance("TLS")
        ctx.init(null, arrayOf(tm), SecureRandom())
        return ctx to observedFp
    }

    private fun constantTimeEquals(a: String, b: String): Boolean {
        val ba = a.toByteArray(Charsets.UTF_8)
        val bb = b.toByteArray(Charsets.UTF_8)
        if (ba.size != bb.size) return false
        var diff = 0
        for (i in ba.indices) diff = diff or (ba[i].toInt() xor bb[i].toInt())
        return diff == 0
    }

    fun mapNetworkException(host: String, port: Int, e: Throwable): ControlError = when (e) {
        is ControlError -> e
        is SocketTimeoutException -> ControlError.Timeout(host, port)
        is ConnectException -> ControlError.Refused(host, port)
        is UnknownHostException -> ControlError.Network("Unknown address '$host'. Enter the Wi-Fi IP shown on the laptop.")
        is SSLHandshakeException -> {
            if (e.cause is CertificateException || e.message?.contains("fingerprint", true) == true) {
                ControlError.CertMismatch()
            } else {
                ControlError.Network("Secure handshake failed: ${e.message ?: "TLS error"}")
            }
        }
        else -> ControlError.Network(e.message ?: e.javaClass.simpleName)
    }

    private val HOST_REGEX = Regex("^[A-Za-z0-9._:\\[\\]-]{1,253}$")
    private const val MAX_RESPONSE_BYTES = 16 * 1024

    private fun openConnection(
        host: String,
        port: Int,
        path: String,
        method: String,
        expectedFp: String?
    ): Pair<HttpsURLConnection, Array<String?>> {
        if (!HOST_REGEX.matches(host) || port !in 1..65535) {
            throw ControlError.Network("Invalid server host or port.")
        }
        val formattedHost = if (host.contains(':') && !host.startsWith("[")) "[$host]" else host
        val url = URL("https://$formattedHost:$port$path")
        val conn = url.openConnection() as HttpsURLConnection
        val (ctx, observed) = buildPinnedSslContext(expectedFp)
        conn.sslSocketFactory = ctx.socketFactory
        // Identity is bound strictly to the pinned SHA-256 X.509 certificate fingerprint on LAN IPs.
        conn.hostnameVerifier = HostnameVerifier { _, _ -> true }
        conn.requestMethod = method
        conn.connectTimeout = CONNECT_TIMEOUT_MS
        conn.readTimeout = READ_TIMEOUT_MS
        conn.useCaches = false
        conn.setRequestProperty("Accept", "application/json")
        if (method == "POST") {
            conn.doOutput = true
            conn.setRequestProperty("Content-Type", "application/json; charset=utf-8")
        }
        return conn to observed
    }

    private fun readBody(conn: HttpsURLConnection): String {
        val stream = if (conn.responseCode in 200..299) conn.inputStream else conn.errorStream
        if (stream == null) return ""
        val buf = ByteArray(1024)
        val out = java.io.ByteArrayOutputStream()
        stream.use { s ->
            while (out.size() < MAX_RESPONSE_BYTES) {
                val n = s.read(buf, 0, minOf(buf.size, MAX_RESPONSE_BYTES - out.size()))
                if (n <= 0) break
                out.write(buf, 0, n)
            }
        }
        return out.toString(Charsets.UTF_8.name())
    }

    fun fetchInfo(host: String, port: Int, expectedFp: String? = null): ServerInfo {
        try {
            val (conn, observed) = openConnection(host, port, "/api/info", "GET", expectedFp)
            try {
                val code = conn.responseCode
                val body = readBody(conn)
                if (code != 200) throw ControlError.Network("HTTP $code from server")
                val tlsFp = observed[0] ?: throw ControlError.CertMismatch()
                val json = JSONObject(body)
                val reportedFp = json.optString("cert_fp", "")
                if (reportedFp.isNotEmpty() && !constantTimeEquals(reportedFp, tlsFp)) {
                    throw ControlError.CertMismatch()
                }
                val udpPort = json.optInt("udp_port", 65531).takeIf { it in 1..65535 } ?: 65531
                return ServerInfo(
                    version = json.optInt("v", 2),
                    name = json.optString("name", host),
                    udpPort = udpPort,
                    certFp = tlsFp,
                    clients = json.optInt("clients", 0),
                    maxClients = json.optInt("max_clients", 16)
                )
            } finally {
                conn.disconnect()
            }
        } catch (e: Throwable) {
            throw mapNetworkException(host, port, e)
        }
    }

    internal fun mapPairForbidden(body: String): ControlError {
        val err = runCatching { JSONObject(body).optString("error", "") }.getOrDefault("")
        return if (err == "pairing_locked") ControlError.PairingLocked() else ControlError.WrongCode()
    }

    fun pair(host: String, port: Int, expectedFp: String, code: String, deviceName: String): PairResult {
        try {
            val (conn, _) = openConnection(host, port, "/api/pair", "POST", expectedFp)
            try {
                val req = JSONObject()
                    .put("code", code.trim().uppercase())
                    .put("device_name", deviceName.take(48))
                    .put("udp_listen_port", 0)
                    .toString()
                    .toByteArray(Charsets.UTF_8)
                conn.outputStream.use { it.write(req) }

                val status = conn.responseCode
                val body = readBody(conn)
                when (status) {
                    200 -> {
                        val j = JSONObject(body)
                        val key = Base64.decode(
                            j.getString("key_b64"),
                            Base64.URL_SAFE or Base64.NO_PADDING or Base64.NO_WRAP
                        )
                        val udpPort = j.optInt("udp_port", 65531)
                        val sampleRate = j.optInt("sample_rate", 48000)
                        val channels = j.optInt("channels", 2)
                        val frameMs = j.optInt("frame_ms", 10)
                        if (key.size != 32 || udpPort !in 1..65535 || sampleRate != 48000 || channels !in 1..2 || frameMs !in listOf(10, 20)) {
                            throw ControlError.Network("Server returned invalid audio session parameters.")
                        }
                        return PairResult(
                            deviceId = j.getString("device_id"),
                            reconnectToken = j.getString("reconnect_token"),
                            sessionId = j.getLong("session_id") and 0xFFFFFFFFL,
                            key = key,
                            udpPort = udpPort,
                            sampleRate = sampleRate,
                            channels = channels,
                            frameMs = frameMs
                        )
                    }
                    403 -> throw mapPairForbidden(body)
                    429 -> {
                        val retry = conn.getHeaderField("Retry-After")?.toIntOrNull() ?: 30
                        throw ControlError.RateLimited(retry)
                    }
                    503 -> throw ControlError.ServerFull()
                    else -> throw ControlError.Network("Pairing failed (HTTP $status)")
                }
            } finally {
                conn.disconnect()
            }
        } catch (e: Throwable) {
            throw mapNetworkException(host, port, e)
        }
    }

    fun reconnect(
        host: String,
        port: Int,
        expectedFp: String,
        deviceId: String,
        reconnectToken: String
    ): ReconnectResult {
        try {
            val (conn, _) = openConnection(host, port, "/api/reconnect", "POST", expectedFp)
            try {
                val req = JSONObject()
                    .put("device_id", deviceId)
                    .put("reconnect_token", reconnectToken)
                    .put("udp_listen_port", 0)
                    .toString()
                    .toByteArray(Charsets.UTF_8)
                conn.outputStream.use { it.write(req) }

                val status = conn.responseCode
                val body = readBody(conn)
                when (status) {
                    200 -> {
                        val j = JSONObject(body)
                        val key = Base64.decode(
                            j.getString("key_b64"),
                            Base64.URL_SAFE or Base64.NO_PADDING or Base64.NO_WRAP
                        )
                        val udpPort = j.optInt("udp_port", 65531)
                        val sampleRate = j.optInt("sample_rate", 48000)
                        val channels = j.optInt("channels", 2)
                        val frameMs = j.optInt("frame_ms", 10)
                        if (key.size != 32 || udpPort !in 1..65535 || sampleRate != 48000 || channels !in 1..2 || frameMs !in listOf(10, 20)) {
                            throw ControlError.Network("Server returned invalid audio session parameters.")
                        }
                        return ReconnectResult(
                            sessionId = j.getLong("session_id") and 0xFFFFFFFFL,
                            key = key,
                            udpPort = udpPort,
                            sampleRate = sampleRate,
                            channels = channels,
                            frameMs = frameMs
                        )
                    }
                    403 -> throw ControlError.Revoked()
                    429 -> {
                        val retry = conn.getHeaderField("Retry-After")?.toIntOrNull() ?: 30
                        throw ControlError.RateLimited(retry)
                    }
                    503 -> throw ControlError.ServerFull()
                    else -> throw ControlError.Network("Reconnect failed (HTTP $status)")
                }
            } finally {
                conn.disconnect()
            }
        } catch (e: Throwable) {
            throw mapNetworkException(host, port, e)
        }
    }

    fun unpair(host: String, port: Int, expectedFp: String, deviceId: String, reconnectToken: String, revoke: Boolean) {
        runCatching {
            val (conn, _) = openConnection(host, port, "/api/unpair", "POST", expectedFp)
            try {
                val req = JSONObject()
                    .put("device_id", deviceId)
                    .put("reconnect_token", reconnectToken)
                    .put("revoke", revoke)
                    .toString()
                    .toByteArray(Charsets.UTF_8)
                conn.outputStream.use { it.write(req) }
                conn.responseCode
            } finally {
                conn.disconnect()
            }
        }
    }

    /** Fast TCP reachability check used by diagnostics UI. */
    fun probeTcp(host: String, port: Int, timeoutMs: Int = 1500): Boolean {
        return try {
            java.net.Socket().use { s ->
                s.connect(InetSocketAddress(host, port), timeoutMs)
                true
            }
        } catch (_: Exception) {
            false
        }
    }
}
