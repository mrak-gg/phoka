package dev.phoka

import android.Manifest
import android.app.Activity
import android.app.KeyguardManager
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Color
import android.graphics.Typeface
import android.net.Uri
import android.os.Bundle
import android.provider.Settings
import android.view.Gravity
import android.view.View
import android.view.WindowManager
import android.widget.Button
import android.widget.LinearLayout
import android.widget.TextView
import java.net.Inet4Address
import java.net.NetworkInterface

/** Only status, pairing and start/stop: everything else is controlled from the PC. */
class MainActivity : Activity() {
    private lateinit var state: TextView
    private lateinit var network: TextView
    private lateinit var toggle: Button
    private lateinit var code: TextView

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val pad = (24 * resources.displayMetrics.density).toInt()
        fun text(size: Float, color: Int = Color.WHITE) = TextView(this).apply {
            textSize = size
            setTextColor(color)
            setPadding(0, pad / 3, 0, pad / 3)
        }
        state = text(24f)
        network = text(16f, Color.LTGRAY)
        toggle = Button(this)
        code = text(24f).apply {
            typeface = Typeface.MONOSPACE
            setTextIsSelectable(true)
        }
        showCode(false)
        setContentView(LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(pad, pad, pad, pad)
            setBackgroundColor(Color.rgb(22, 24, 29))
            fitsSystemWindows = true
            addView(state)
            addView(network)
            addView(text(16f, Color.LTGRAY).apply { text = "To pair, type this code in Phoka on your PC. Only needed once, on the same Wi-Fi." })
            addView(code)
            addView(toggle)
        })
    }

    override fun onStart() {
        super.onStart()
        CameraService.status.listener = { runOnUiThread { render(it) } }
        render(CameraService.status.value)
        if (granted()) start() else requestPermissions(arrayOf(Manifest.permission.CAMERA, Manifest.permission.POST_NOTIFICATIONS), 1)
    }

    override fun onStop() {
        CameraService.status.listener = null
        super.onStop()
    }

    /** This screen shows above the lock screen, where the code must stay hidden. */
    private fun showCode(focused: Boolean) {
        val visible = focused && !getSystemService(KeyguardManager::class.java).isKeyguardLocked
        code.text = if (visible) pairingCode(this).chunked(4).joinToString("-") else "Unlock and tap to see"
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) = showCode(hasFocus)

    // A fingerprint can unlock without the focus changing.
    override fun onUserInteraction() = showCode(hasWindowFocus())

    override fun onRequestPermissionsResult(request: Int, permissions: Array<String>, results: IntArray) {
        if (granted()) start() else render(null)
    }

    private fun granted() = checkSelfPermission(Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED

    private fun start() = startForegroundService(Intent(this, CameraService::class.java))

    private fun render(status: String?) {
        // Android only keeps the Wi-Fi radio in low-latency mode while the screen is on, so stay on but dark.
        val streaming = status?.contains("Wi-Fi") == true
        if (streaming) window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON) else window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        window.attributes = window.attributes.apply {
            screenBrightness = if (streaming) 0.01f else WindowManager.LayoutParams.BRIGHTNESS_OVERRIDE_NONE
        }
        state.text = status ?: if (granted()) "Stopped" else "Camera permission is needed"
        network.text = addresses().let { if (it.isEmpty()) "Not on Wi-Fi" else "Wi-Fi address: ${it.joinToString()}" }
        network.visibility = if (status == null) View.GONE else View.VISIBLE
        toggle.text = if (status != null) "Stop" else if (granted()) "Start" else "Open settings"
        toggle.setOnClickListener {
            when {
                status != null -> stopService(Intent(this, CameraService::class.java))
                granted() -> start()
                else -> startActivity(Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.parse("package:$packageName")))
            }
        }
    }

    private fun addresses() = NetworkInterface.getNetworkInterfaces().toList()
        .filter { it.isUp && it.name.startsWith("wlan") }
        .flatMap { it.inetAddresses.toList() }
        .filterIsInstance<Inet4Address>().map { it.hostAddress }
}
