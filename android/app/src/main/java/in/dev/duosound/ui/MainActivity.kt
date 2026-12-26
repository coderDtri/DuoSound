package `in`.dev.duosound.ui

import android.Manifest
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.content.pm.PackageManager
import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.IBinder
import android.os.PowerManager
import android.provider.Settings
import android.view.Gravity
import android.view.ViewGroup
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.SeekBar
import android.widget.TextView
import androidx.activity.result.contract.ActivityResultContracts
import androidx.appcompat.app.AlertDialog
import androidx.appcompat.app.AppCompatActivity
import androidx.core.content.ContextCompat
import com.journeyapps.barcodescanner.ScanContract
import com.journeyapps.barcodescanner.ScanOptions
import `in`.dev.duosound.audio.AudioPlaybackService
import `in`.dev.duosound.audio.StreamStats
import `in`.dev.duosound.net.ControlClient
import `in`.dev.duosound.net.ControlError
import `in`.dev.duosound.net.DiscoveredServer
import `in`.dev.duosound.net.ServerDiscovery
import `in`.dev.duosound.protocol.Protocol
import `in`.dev.duosound.protocol.QrPairingInfo
import `in`.dev.duosound.store.PairingStore
import `in`.dev.duosound.store.SavedPairing

/**
 * DuoSound v3 Android console UI (unslop-crafted):
 * Graphite neutral ramp (#141416 / #1C1C1F / #26262A / #2E2E33), single studio-teal accent (#2DD4BF),
 * crisp 4dp spacing rhythm, monospace tabular telemetry, zero hype copy or decorative noise.
 */
class MainActivity : AppCompatActivity() {
    private lateinit var store: PairingStore
    private lateinit var discovery: ServerDiscovery
    private var service: AudioPlaybackService? = null
    private var bound = false

    private lateinit var statusDot: TextView
    private lateinit var statusView: TextView
    private lateinit var statsView: TextView
    private lateinit var errorView: TextView
    private lateinit var discoveredContainer: LinearLayout
    private lateinit var hostInput: EditText
    private lateinit var codeInput: EditText
    private lateinit var connectBtn: Button
    private lateinit var delayLabel: TextView
    private lateinit var delaySlider: SeekBar

    private val cBg = Color.parseColor("#141416")
    private val cCard = Color.parseColor("#1C1C1F")
    private val cRaised = Color.parseColor("#26262A")
    private val cBorder = Color.parseColor("#2E2E33")
    private val cText = Color.parseColor("#F2F2F4")
    private val cText2 = Color.parseColor("#A1A1AA")
    private val cText3 = Color.parseColor("#6E6E77")
    private val cAccent = Color.parseColor("#2DD4BF")
    private val cAccentInk = Color.parseColor("#0B1413")
    private val cOk = Color.parseColor("#4ADE80")
    private val cWarn = Color.parseColor("#FBBF24")
    private val cDanger = Color.parseColor("#F87171")

    private val qrLauncher = registerForActivityResult(ScanContract()) { result ->
        val contents = result.contents ?: return@registerForActivityResult
        handlePairingUri(contents, requireConfirm = false)
    }

    private val notifPermissionLauncher = registerForActivityResult(
        ActivityResultContracts.RequestPermission()
    ) { /* non-fatal if denied */ }

    private val conn = object : ServiceConnection {
        override fun onServiceConnected(name: ComponentName, binder: IBinder) {
            val svc = (binder as AudioPlaybackService.LocalBinder).getService()
            service = svc
            bound = true
            svc.statsListener = { s -> runOnUiThread { renderStats(s) } }
            renderStats(svc.currentStats)
        }

        override fun onServiceDisconnected(name: ComponentName) {
            service?.statsListener = null
            service = null
            bound = false
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        store = PairingStore(this)
        window.statusBarColor = cBg
        window.navigationBarColor = cBg
        buildUi()
        requestNotifPermissionIfNeeded()

        discovery = ServerDiscovery(this) { servers ->
            runOnUiThread { renderDiscovered(servers) }
        }

        val saved = store.load()
        if (saved != null) {
            hostInput.setText("${saved.host}:${saved.tcpPort}")
            delaySlider.progress = saved.syncDelayMs
            delayLabel.text = "Sync delay  ·  ${saved.syncDelayMs} ms"
        }

        intent?.dataString?.let { handlePairingUri(it, requireConfirm = true) }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        intent.dataString?.let { handlePairingUri(it, requireConfirm = true) }
    }

    override fun onStart() {
        super.onStart()
        val svcIntent = Intent(this, AudioPlaybackService::class.java)
        bindService(svcIntent, conn, Context.BIND_AUTO_CREATE)
        discovery.start()
    }

    override fun onStop() {
        discovery.stop()
        if (bound) {
            service?.statsListener = null
            unbindService(conn)
            bound = false
        }
        super.onStop()
    }

    private fun dp(v: Int): Int = (v * resources.displayMetrics.density).toInt()

    private fun roundedBg(fill: Int, stroke: Int = cBorder, radiusDp: Int = 12): GradientDrawable =
        GradientDrawable().apply {
            shape = GradientDrawable.RECTANGLE
            cornerRadius = dp(radiusDp).toFloat()
            setColor(fill)
            setStroke(dp(1), stroke)
        }

    private fun card(): LinearLayout = LinearLayout(this).apply {
        orientation = LinearLayout.VERTICAL
        background = roundedBg(cCard, cBorder, 14)
        setPadding(dp(18), dp(16), dp(18), dp(16))
        layoutParams = LinearLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT,
            ViewGroup.LayoutParams.WRAP_CONTENT
        ).apply { bottomMargin = dp(12) }
    }

    private fun styledButton(label: String, primary: Boolean = false, onClick: () -> Unit): Button =
        Button(this).apply {
            text = label
            isAllCaps = false
            textSize = 14f
            setTextColor(if (primary) cAccentInk else cText)
            background = roundedBg(if (primary) cAccent else cRaised, if (primary) cAccent else cBorder, 10)
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                dp(46)
            ).apply { topMargin = dp(8) }
            setOnClickListener { onClick() }
        }

    private fun buildUi() {
        val scroll = ScrollView(this).apply { setBackgroundColor(cBg) }
        val root = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(20), dp(48), dp(20), dp(32))
        }
        scroll.addView(root)

        // Header
        root.addView(TextView(this).apply {
            text = "DuoSound v3"
            textSize = 24f
            setTextColor(cText)
            typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
        })
        root.addView(TextView(this).apply {
            text = "Low-latency LAN audio receiver with auto-sync"
            textSize = 13f
            setTextColor(cText2)
            setPadding(0, dp(2), 0, dp(16))
        })

        // Status Card
        val statusCard = card()
        val statusRow = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }
        statusDot = TextView(this).apply {
            text = "●"
            textSize = 12f
            setTextColor(cWarn)
            setPadding(0, 0, dp(8), 0)
        }
        statusView = TextView(this).apply {
            text = "Ready"
            textSize = 16f
            setTextColor(cText)
            typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
        }
        statusRow.addView(statusDot)
        statusRow.addView(statusView)
        statusCard.addView(statusRow)

        statsView = TextView(this).apply {
            text = "Opus · Encrypted UDP · Auto-sync on"
            textSize = 12f
            setTextColor(cText2)
            typeface = Typeface.MONOSPACE
            setPadding(0, dp(6), 0, 0)
        }
        statusCard.addView(statsView)

        errorView = TextView(this).apply {
            textSize = 12f
            setTextColor(cDanger)
            setPadding(0, dp(6), 0, 0)
        }
        statusCard.addView(errorView)

        statusCard.addView(styledButton("Scan QR code on laptop", primary = true) {
            val opts = ScanOptions()
                .setPrompt("Point at the QR code in DuoSound v3")
                .setBeepEnabled(false)
                .setOrientationLocked(false)
            qrLauncher.launch(opts)
        })

        connectBtn = styledButton("Play saved laptop") { onPrimaryAction() }
        statusCard.addView(connectBtn)
        root.addView(statusCard)

        // Sync Delay Card
        val syncCard = card()
        delayLabel = TextView(this).apply {
            text = "Sync delay  ·  0 ms"
            textSize = 14f
            setTextColor(cText)
            typeface = Typeface.MONOSPACE
        }
        syncCard.addView(delayLabel)
        syncCard.addView(TextView(this).apply {
            text = "Align this device with your other speakers (auto-sync trims drift automatically)"
            textSize = 12f
            setTextColor(cText3)
            setPadding(0, dp(4), 0, dp(8))
        })
        delaySlider = SeekBar(this).apply {
            max = 500
            setOnSeekBarChangeListener(object : SeekBar.OnSeekBarChangeListener {
                override fun onProgressChanged(sb: SeekBar?, progress: Int, fromUser: Boolean) {
                    delayLabel.text = "Sync delay  ·  $progress ms"
                    if (fromUser) service?.setSyncDelayMs(progress)
                }
                override fun onStartTrackingTouch(sb: SeekBar?) {}
                override fun onStopTrackingTouch(sb: SeekBar?) {}
            })
        }
        syncCard.addView(delaySlider)
        root.addView(syncCard)

        // Discovery Card
        val discCard = card()
        discCard.addView(TextView(this).apply {
            text = "Nearby laptops"
            textSize = 14f
            setTextColor(cText)
            typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
            setPadding(0, 0, 0, dp(8))
        })
        discoveredContainer = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
        }
        discCard.addView(discoveredContainer)
        root.addView(discCard)

        // Manual Fallback Card
        val manualCard = card()
        manualCard.addView(TextView(this).apply {
            text = "Manual IP and code"
            textSize = 14f
            setTextColor(cText)
            typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
            setPadding(0, 0, 0, dp(8))
        })
        hostInput = EditText(this).apply {
            hint = "Wi-Fi IP:port, e.g. 10.221.154.79:65530"
            setHintTextColor(cText3)
            setTextColor(cText)
            typeface = Typeface.MONOSPACE
            textSize = 13f
            isSingleLine = true
            background = roundedBg(cRaised, cBorder, 8)
            setPadding(dp(12), dp(10), dp(12), dp(10))
        }
        manualCard.addView(hostInput)
        codeInput = EditText(this).apply {
            hint = "6-character code"
            setHintTextColor(cText3)
            setTextColor(cText)
            typeface = Typeface.MONOSPACE
            textSize = 13f
            isSingleLine = true
            background = roundedBg(cRaised, cBorder, 8)
            setPadding(dp(12), dp(10), dp(12), dp(10))
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT
            ).apply { topMargin = dp(8) }
        }
        manualCard.addView(codeInput)
        manualCard.addView(styledButton("Pair and play") { pairManually() })
        root.addView(manualCard)

        // Screen-off battery helper
        root.addView(styledButton("Allow screen-off playback (battery tip)") { promptBatteryUnrestricted() })

        setContentView(scroll, ViewGroup.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT,
            ViewGroup.LayoutParams.MATCH_PARENT
        ))
    }

    private fun onPrimaryAction() {
        val svc = service
        if (svc?.currentStats?.connected == true) {
            startService(Intent(this, AudioPlaybackService::class.java).setAction(AudioPlaybackService.ACTION_STOP))
            return
        }
        val saved = store.load()
        if (saved != null) {
            startPlaybackService(saved)
        } else {
            errorView.text = "Scan the QR code on your laptop or enter its Wi-Fi IP and code below."
        }
    }

    private fun renderDiscovered(servers: List<DiscoveredServer>) {
        discoveredContainer.removeAllViews()
        if (servers.isEmpty()) {
            discoveredContainer.addView(TextView(this).apply {
                text = "Searching... QR pairing always works on phone hotspots"
                textSize = 12f
                setTextColor(cText3)
            })
            return
        }
        for (s in servers) {
            discoveredContainer.addView(styledButton("${s.name}  ·  ${s.host}:${s.tcpPort}") {
                hostInput.setText("${s.host}:${s.tcpPort}")
                codeInput.requestFocus()
            })
        }
    }

    private fun handlePairingUri(raw: String, requireConfirm: Boolean) {
        val qr = QrPairingInfo.parse(raw)
        if (qr == null) {
            errorView.text = "Invalid DuoSound QR code."
            return
        }
        if (requireConfirm) {
            val shortFp = ControlClient.shortFingerprint(qr.certFp)
            AlertDialog.Builder(this)
                .setTitle("Pair with ${qr.host}:${qr.tcpPort}?")
                .setMessage("External link requested pairing.\n\nFingerprint: $shortFp\n\nConfirm only if you recognize this laptop.")
                .setPositiveButton("Pair and play") { _, _ ->
                    pairWith(qr.host, qr.tcpPort, qr.certFp, qr.code)
                }
                .setNegativeButton("Cancel", null)
                .show()
        } else {
            pairWith(qr.host, qr.tcpPort, qr.certFp, qr.code)
        }
    }

    private fun pairManually() {
        val rawHost = hostInput.text.toString().trim()
            .removePrefix("https://")
            .removePrefix("http://")
            .substringBefore('/')
        val code = codeInput.text.toString().trim().uppercase()
        if (rawHost.isEmpty() || code.length != 6) {
            errorView.text = "Enter the laptop Wi-Fi IP (e.g. 10.221.154.79:65530) and 6-character code."
            return
        }
        val host = rawHost.substringBefore(':')
        val port = rawHost.substringAfter(':', "").toIntOrNull() ?: Protocol.DEFAULT_TCP_PORT

        errorView.text = ""
        statusView.text = "Checking $host:$port..."
        Thread {
            try {
                val info = ControlClient.fetchInfo(host, port, null)
                val shortFp = ControlClient.shortFingerprint(info.certFp)
                runOnUiThread {
                    AlertDialog.Builder(this)
                        .setTitle("Trust ${info.name}?")
                        .setMessage("Verify security fingerprint matches your laptop:\n\n$shortFp")
                        .setPositiveButton("Pair and play") { _, _ ->
                            pairWith(host, port, info.certFp, code)
                        }
                        .setNegativeButton("Cancel", null)
                        .show()
                }
            } catch (e: ControlError) {
                runOnUiThread {
                    statusView.text = "Cannot reach laptop"
                    errorView.text = e.userMessage
                }
            }
        }.start()
    }

    private fun pairWith(host: String, port: Int, certFp: String, code: String) {
        errorView.text = ""
        statusView.text = "Pairing with $host:$port..."
        val deviceName = "${Build.MANUFACTURER} ${Build.MODEL}".trim()
        Thread {
            try {
                val info = ControlClient.fetchInfo(host, port, certFp)
                val paired = ControlClient.pair(host, port, certFp, code, deviceName)
                val saved = SavedPairing(
                    host = host,
                    tcpPort = port,
                    udpPort = paired.udpPort,
                    certFp = certFp,
                    serverName = info.name,
                    deviceId = paired.deviceId,
                    reconnectToken = paired.reconnectToken,
                    syncDelayMs = store.loadSyncDelayMs()
                )
                store.save(saved)
                runOnUiThread {
                    hostInput.setText("$host:$port")
                    startPlaybackService(saved)
                }
            } catch (e: ControlError) {
                runOnUiThread {
                    statusView.text = "Pairing failed"
                    errorView.text = e.userMessage
                }
            }
        }.start()
    }

    private fun startPlaybackService(pairing: SavedPairing) {
        val startIntent = Intent(this, AudioPlaybackService::class.java).setAction(AudioPlaybackService.ACTION_START)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            startForegroundService(startIntent)
        } else {
            startService(startIntent)
        }
        service?.startStreaming(pairing)
    }

    private fun renderStats(s: StreamStats) {
        statusDot.setTextColor(if (s.connected) cOk else cWarn)
        statusView.text = if (s.serverName.isNotEmpty()) "${s.status}  ·  ${s.serverName}" else s.status
        statsView.text = if (s.connected) {
            "RTT ${s.rttMs}ms  ·  Jitter ${s.jitterMs}ms  ·  Buf ${s.bufferMs}ms  ·  Lost ${s.lostPackets}"
        } else {
            "Opus · Encrypted UDP · Auto-sync on"
        }
        errorView.text = s.error ?: ""
        connectBtn.text = if (s.connected) "Stop" else "Play saved laptop"
    }

    private fun requestNotifPermissionIfNeeded() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            if (ContextCompat.checkSelfPermission(this, Manifest.permission.POST_NOTIFICATIONS)
                != PackageManager.PERMISSION_GRANTED
            ) {
                notifPermissionLauncher.launch(Manifest.permission.POST_NOTIFICATIONS)
            }
        }
    }

    private fun promptBatteryUnrestricted() {
        val pm = getSystemService(Context.POWER_SERVICE) as? PowerManager
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M && pm?.isIgnoringBatteryOptimizations(packageName) == false) {
            runCatching {
                startActivity(
                    Intent(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS)
                        .setData(Uri.parse("package:$packageName"))
                )
            }
        } else {
            AlertDialog.Builder(this)
                .setTitle("Samsung / Xiaomi battery setting")
                .setMessage(
                    "DuoSound is exempted from Android battery optimization.\n\n" +
                        "On Samsung (One UI) or Xiaomi (HyperOS/MIUI), also set:\n" +
                        "Settings → Apps → DuoSound → Battery → Unrestricted"
                )
                .setPositiveButton("OK", null)
                .show()
        }
    }
}
