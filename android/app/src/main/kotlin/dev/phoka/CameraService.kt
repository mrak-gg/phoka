package dev.phoka

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.ServiceInfo
import android.net.LocalServerSocket
import android.net.wifi.WifiManager
import android.os.BatteryManager
import android.os.Build
import android.os.PowerManager
import android.util.Log
import android.view.OrientationEventListener
import org.json.JSONObject
import java.io.Closeable
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetSocketAddress
import java.net.ServerSocket
import java.nio.ByteBuffer
import java.security.SecureRandom
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.atomic.AtomicReference
import kotlin.concurrent.thread

const val PORT = 4748
private const val TAG = "phoka"
private const val STOP = "stop"
// No I, L, O, U: hard to misread. 12 characters = 60 bits.
private const val ALPHABET = "0123456789ABCDEFGHJKMNPQRSTVWXYZ"

fun pairingCode(context: Context): String {
    val prefs = context.getSharedPreferences("phoka", Context.MODE_PRIVATE)
    return prefs.getString("code", null) ?: SecureRandom().let { r ->
        (1..12).map { ALPHABET[r.nextInt(32)] }.joinToString("")
    }.also { prefs.edit().putString("code", it).commit() }
}

/** Waits for a PC over USB (adb) or Wi-Fi. The camera is only open while one is connected. */
class CameraService : Service() {
    private val sockets = mutableListOf<Closeable>()
    private val client = AtomicReference<Link?>()
    private lateinit var wake: PowerManager.WakeLock
    private lateinit var wifi: List<WifiManager.WifiLock>
    private lateinit var multicast: WifiManager.MulticastLock
    private lateinit var orientation: OrientationEventListener
    @Volatile private var deviceOrientation = 270 // landscape, the usual webcam position
    @Volatile private var stopped = false

    override fun onBind(intent: Intent?) = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == STOP) stopSelf()
        return START_NOT_STICKY
    }

    override fun onCreate() {
        super.onCreate()
        getSystemService(NotificationManager::class.java)
            .createNotificationChannel(NotificationChannel("camera", "Camera", NotificationManager.IMPORTANCE_LOW))
        val note = notification("Waiting for your PC")
        if (Build.VERSION.SDK_INT >= 30) startForeground(1, note, ServiceInfo.FOREGROUND_SERVICE_TYPE_CAMERA) else startForeground(1, note)

        wake = getSystemService(PowerManager::class.java).newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "phoka:stream")
        val wm = applicationContext.getSystemService(WifiManager::class.java)
        // Low latency only counts while our screen is showing; high performance covers screen-off on older Android.
        @Suppress("DEPRECATION")
        wifi = listOf(WifiManager.WIFI_MODE_FULL_LOW_LATENCY, WifiManager.WIFI_MODE_FULL_HIGH_PERF).map { wm.createWifiLock(it, "phoka") }
        multicast = wm.createMulticastLock("phoka").apply { acquire() }
        orientation = object : OrientationEventListener(this) {
            override fun onOrientationChanged(degrees: Int) {
                if (degrees == ORIENTATION_UNKNOWN) return
                // Hysteresis: only switch when clearly within a new quadrant.
                val nearest = (degrees + 45) / 90 % 4 * 90
                val off = Math.floorMod(degrees - nearest + 180, 360) - 180
                if (Math.abs(off) < 30) deviceOrientation = nearest
            }
        }

        status.value = "Waiting for your PC"
        listen("usb", ::serveUsb)
        listen("wifi", ::serveWifi)
        listen("discovery", ::serveDiscovery)
    }

    override fun onDestroy() {
        stopped = true
        synchronized(sockets) { sockets.forEach { runCatching { it.close() } } }
        client.get()?.runCatching { close() }
        multicast.release()
        status.value = null
        super.onDestroy()
    }

    private fun notification(text: String): Notification {
        val open = PendingIntent.getActivity(this, 0, Intent(this, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE)
        val stop = PendingIntent.getService(this, 1, Intent(this, CameraService::class.java).setAction(STOP), PendingIntent.FLAG_IMMUTABLE)
        return Notification.Builder(this, "camera")
            .setSmallIcon(R.drawable.ic_stat).setContentTitle("Phoka").setContentText(text)
            .setContentIntent(open).setOngoing(true)
            .addAction(Notification.Action.Builder(null, "Stop", stop).build())
            .build()
    }

    private fun show(text: String) {
        if (stopped) return
        status.value = text
        getSystemService(NotificationManager::class.java).notify(1, notification(text))
    }

    private fun <T : Closeable> track(socket: T): T {
        synchronized(sockets) { if (stopped) socket.close() else sockets += socket }
        return socket
    }

    private fun listen(name: String, serve: () -> Unit) = thread(name = name) {
        while (!stopped) {
            try {
                serve()
            } catch (e: Exception) {
                if (stopped) return@thread
                Log.w(TAG, "$name listener", e)
                Thread.sleep(1000)
            }
        }
    }

    private fun serveUsb() {
        val server = LocalServerSocket("dev.phoka")
        // LocalServerSocket.close() does not wake accept(), so onDestroy connects to it instead.
        track(Closeable { android.net.LocalSocket().use { it.connect(server.localSocketAddress) } })
        server.use {
            while (!stopped) {
                val s = server.accept()
                // adbd runs as shell or root. Any other app on the phone must not get the camera this way.
                if (stopped || s.peerCredentials.uid !in setOf(0, 2000)) {
                    s.close()
                    continue
                }
                thread(name = "client") {
                    s.soTimeout = 5000
                    handle("USB", s) {
                        // shutdown wakes a blocked read, plain close does not.
                        Link(s.inputStream, s.outputStream, null, Closeable { runCatching { s.shutdownInput(); s.shutdownOutput() }; s.close() })
                    }
                }
            }
        }
    }

    private fun serveWifi() = track(ServerSocket()).use { server ->
        server.reuseAddress = true
        server.bind(InetSocketAddress(PORT))
        while (!stopped) {
            val s = server.accept()
            thread(name = "client") {
                s.soTimeout = 5000
                s.tcpNoDelay = true
                s.trafficClass = 0xB8 // the Wi-Fi radio sends this in its video queue, ahead of other traffic
                handle("Wi-Fi", s) { Link(s.getInputStream(), s.getOutputStream(), pairingCode(this).toByteArray(), s) }
            }
        }
    }

    private fun serveDiscovery() = track(DatagramSocket(null)).use { socket ->
        socket.reuseAddress = true
        socket.bind(InetSocketAddress(PORT))
        val buf = ByteArray(64)
        while (!stopped) {
            val p = DatagramPacket(buf, buf.size)
            socket.receive(p)
            if (String(p.data, 0, p.length) != "PHOKA?") continue
            val reply = "PHOKA!${Build.MODEL}".toByteArray()
            runCatching { socket.send(DatagramPacket(reply, reply.size, p.socketAddress)) }
        }
    }

    private fun handle(via: String, socket: Closeable, connect: () -> Link) {
        var link: Link? = null
        try {
            link = connect()
            // Nothing is sent and no camera opens until the PC has proven it knows the pairing code.
            val message = link.read()
            if (!client.compareAndSet(null, link)) return
            show("Connected over $via")
            stream(link, via == "USB", message)
        } catch (e: Exception) {
            Log.i(TAG, "$via client ended: $e")
        } finally {
            runCatching { socket.close() }
            if (link != null && client.compareAndSet(link, null)) show("Waiting for your PC")
        }
    }

    private fun stream(link: Link, usb: Boolean, first: ByteArray) {
        val queue = LinkedBlockingQueue<ByteArray>()
        var error: String? = null
        val pacer = Pacer(0)
        var phoneMs = 0f // capture to encoded, running average
        lateinit var streamer: Streamer
        streamer = Streamer(this, onVideo = { key, captureUs, data ->
            // A keyframe means a fresh encoder or a request after an error.
            if (key) pacer.reset()
            phoneMs += ((System.nanoTime() / 1000 - captureUs) / 1000f - phoneMs) / 16
            pacer.sent(captureUs, data.size, System.nanoTime())
            streamer.adapt(pacer.bitrate, pacer.paused)
            queue.add(ByteBuffer.allocate(10 + data.size).put(MSG_VIDEO).put(if (key) 1 else 0).putLong(captureUs).put(data).array())
        }, onError = { error = it })

        wake.acquire()
        wifi.forEach { it.acquire() }
        mainExecutor.execute { orientation.enable() }
        val writer = thread(name = "writer") {
            try {
                val info = JSONObject().put("name", Build.MODEL).put("cameras", streamer.cameras())
                if (usb) info.put("code", pairingCode(this)) // pairs Wi-Fi automatically
                link.write(message(MSG_JSON, info))
                var nextStatus = 0L
                while (true) {
                    val now = System.nanoTime()
                    if (now >= nextStatus) {
                        link.write(message(MSG_STATUS, status(streamer, error).put("phone_ms", phoneMs.toDouble())))
                        nextStatus = now + 500_000_000
                    }
                    queue.poll(200, java.util.concurrent.TimeUnit.MILLISECONDS)?.let(link::write)
                }
            } catch (e: Exception) {
                Log.i(TAG, "writer ended: $e")
                runCatching { link.close() }
            }
        }
        try {
            var m = first
            while (!stopped) {
                when (m[0]) {
                    MSG_JSON -> JSONObject(String(m, 1, m.size - 1)).let {
                        pacer.limit(it.getInt("bitrate"))
                        streamer.apply(it)
                        streamer.adapt(pacer.bitrate, pacer.paused)
                    }
                    MSG_ACK -> {
                        pacer.acked(ByteBuffer.wrap(m).getLong(1), System.nanoTime())
                        streamer.adapt(pacer.bitrate, pacer.paused)
                    }
                    MSG_PING -> queue.add(m.copyOf(9) + ByteBuffer.allocate(8).putLong(System.nanoTime() / 1000).array())
                    MSG_KEYFRAME -> streamer.requestKeyframe()
                }
                m = link.read()
            }
        } finally {
            runCatching { link.close() }
            writer.interrupt()
            writer.join()
            streamer.release()
            mainExecutor.execute { orientation.disable() }
            wifi.forEach { it.release() }
            wake.release()
        }
    }

    private fun message(type: Byte, json: JSONObject) = byteArrayOf(type) + json.toString().toByteArray()

    private fun status(streamer: Streamer, error: String?): JSONObject {
        val battery = registerReceiver(null, IntentFilter(Intent.ACTION_BATTERY_CHANGED))
        // Clockwise turn that makes the frame upright, per the Camera2 JPEG_ORIENTATION docs.
        val rotation = streamer.mount?.let { (sensor, front) ->
            Math.floorMod(if (front) sensor - deviceOrientation else sensor + deviceOrientation, 360)
        } ?: 0
        return JSONObject()
            .put("live", streamer.live)
            .put("rotation", rotation)
            .put("battery", battery?.getIntExtra(BatteryManager.EXTRA_LEVEL, -1) ?: -1)
            .put("charging", (battery?.getIntExtra(BatteryManager.EXTRA_PLUGGED, 0) ?: 0) != 0)
            .put("temperature", (battery?.getIntExtra(BatteryManager.EXTRA_TEMPERATURE, 0) ?: 0) / 10.0)
            .put("error", error)
    }

    companion object {
        /** Null while stopped. */
        val status = Observable<String?>(null)
    }
}

class Observable<T>(initial: T) {
    @Volatile var listener: ((T) -> Unit)? = null
    @Volatile var value: T = initial
        set(v) { field = v; listener?.invoke(v) }
}
