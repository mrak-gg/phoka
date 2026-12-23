package dev.phoka

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Rect
import android.hardware.camera2.CameraAccessException
import android.hardware.camera2.CameraCaptureSession
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraDevice
import android.hardware.camera2.CameraManager
import android.hardware.camera2.CaptureRequest
import android.hardware.camera2.CaptureResult
import android.hardware.camera2.TotalCaptureResult
import android.hardware.camera2.params.MeteringRectangle
import android.hardware.camera2.params.OutputConfiguration
import android.hardware.camera2.params.SessionConfiguration
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.HandlerThread
import android.util.Log
import android.util.Range
import android.view.Surface
import org.json.JSONArray
import org.json.JSONObject
import kotlin.math.abs

private const val TAG = "phoka"
private const val AVC = MediaFormat.MIMETYPE_VIDEO_AVC

/** Camera2 straight into the hardware H.264 encoder. Everything runs on one handler thread. */
class Streamer(
    context: Context,
    private val onVideo: (key: Boolean, captureUs: Long, data: ByteArray) -> Unit,
    private val onError: (String?) -> Unit,
) {
    private val manager = context.getSystemService(CameraManager::class.java)
    private val thread = HandlerThread("camera").apply { start() }
    private val handler = Handler(thread.looper)

    private var want: JSONObject? = null
    private var running: List<Any>? = null
    private var generation = 0
    private var device: CameraDevice? = null
    private var session: CameraCaptureSession? = null
    private var codec: MediaCodec? = null
    private var surface: Surface? = null
    private var chars: CameraCharacteristics? = null
    /** Set when the lens is only reachable through the logical camera it belongs to. */
    private var physical: String? = null
    private var bitrate = 0
    private var paused = false

    /** Latest exposure values, shown on the PC. */
    @Volatile var live = JSONObject()
        private set

    /** Sensor orientation and facing of the open camera, for upright rotation. */
    @Volatile var mount: Pair<Int, Boolean>? = null
        private set

    fun apply(settings: JSONObject) = handler.post {
        want = settings
        guarded {
            // Stabilization is a session parameter: changing it on a live session stalls the camera.
            val key = listOf("camera", "width", "height", "fps", "stabilization").map(settings::get)
            if (key != running) open(key, settings) else update(settings)
        }
    }

    /** Follow the network: change quality, or skip camera frames before they are encoded. */
    fun adapt(rate: Int, pause: Boolean) = handler.post {
        val c = codec ?: return@post
        if (rate == bitrate && pause == paused) return@post
        c.runCatching {
            setParameters(Bundle().apply {
                if (rate != bitrate) putInt(MediaCodec.PARAMETER_KEY_VIDEO_BITRATE, rate)
                if (pause != paused) putInt(MediaCodec.PARAMETER_KEY_SUSPEND, if (pause) 1 else 0)
            })
        }.onFailure { Log.w(TAG, "encoder ignored a change: $it") }
        bitrate = rate
        paused = pause
    }

    fun requestKeyframe() = handler.post {
        codec?.runCatching { setParameters(Bundle().apply { putInt(MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME, 0) }) }
    }

    fun release() {
        handler.post {
            want = null
            close()
            thread.quitSafely()
        }
    }

    private fun guarded(block: () -> Unit) {
        try {
            block()
        } catch (e: Exception) {
            fail(e.message ?: e.javaClass.simpleName)
        }
    }

    /** Report, tear down, and retry while a PC still wants video (e.g. another app took the camera). */
    private fun fail(message: String) {
        Log.w(TAG, "camera: $message")
        close()
        onError(message)
        val gen = generation
        handler.postDelayed({ if (gen == generation) want?.let(::apply) }, 2000)
    }

    private fun close() {
        generation++
        running = null
        mount = null
        runCatching { session?.close() }
        runCatching { device?.close() }
        runCatching { codec?.stop() }
        runCatching { codec?.release() }
        surface?.release()
        session = null; device = null; codec = null; surface = null
    }

    private fun open(key: List<Any>, s: JSONObject) {
        close()
        running = key
        val id = s.getString("camera")
        val c = manager.getCameraCharacteristics(id)
        chars = c
        physical = null
        try {
            connect(id)
        } catch (e: Exception) {
            // Samsung's extra lenses are not cameras of their own, only parts of the main one.
            val parent = manager.cameraIdList.firstOrNull { it != id && id in manager.getCameraCharacteristics(it).physicalCameraIds } ?: throw e
            generation++ // the failed attempt also reports through its callback
            physical = id
            connect(parent)
        }
        startEncoder(s.getInt("width"), s.getInt("height"), s.getInt("fps"), s.getInt("bitrate"), generation)
        mount = c.get(CameraCharacteristics.SENSOR_ORIENTATION)!! to c.isFront()
    }

    @SuppressLint("MissingPermission") // The service only starts once CAMERA is granted.
    private fun connect(id: String) {
        val gen = generation
        manager.openCamera(id, object : CameraDevice.StateCallback() {
            override fun onOpened(d: CameraDevice) {
                if (gen != generation) return d.close()
                device = d
                guarded { startSession(d, gen) }
            }

            override fun onDisconnected(d: CameraDevice) {
                d.close()
                if (gen == generation) fail("Another app is using the camera")
            }

            override fun onError(d: CameraDevice, error: Int) {
                d.close()
                if (gen == generation) fail(if (error <= ERROR_MAX_CAMERAS_IN_USE) "Camera is in use" else "Camera error $error")
            }
        }, handler)
    }

    private fun startEncoder(w: Int, h: Int, fps: Int, rate: Int, gen: Int) {
        val enc = MediaCodec.createEncoderByType(AVC)
        codec = enc
        val video = enc.codecInfo.getCapabilitiesForType(AVC).videoCapabilities!!
        val format = MediaFormat.createVideoFormat(AVC, w, h).apply {
            setInteger(MediaFormat.KEY_COLOR_FORMAT, MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface)
            setInteger(MediaFormat.KEY_BIT_RATE, rate)
            setInteger(MediaFormat.KEY_BITRATE_MODE, MediaCodecInfo.EncoderCapabilities.BITRATE_MODE_CBR)
            setInteger(MediaFormat.KEY_FRAME_RATE, fps)
            // Keyframes are big bursts that delay what follows. The link is reliable, so the PC asks when it needs one.
            // Not -1: some older encoders then make every frame a keyframe.
            setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 3600)
            // Run the encoder faster than needed: each frame is finished sooner.
            listOf(4, 2).firstOrNull { video.areSizeAndRateSupported(w, h, fps * it.toDouble()) }?.let { setInteger(MediaFormat.KEY_OPERATING_RATE, fps * it) }
            setInteger(MediaFormat.KEY_MAX_B_FRAMES, 0)
            setInteger(MediaFormat.KEY_LATENCY, 1)
            setInteger(MediaFormat.KEY_PRIORITY, 0)
            setInteger(MediaFormat.KEY_COLOR_STANDARD, MediaFormat.COLOR_STANDARD_BT709)
            setInteger(MediaFormat.KEY_COLOR_RANGE, MediaFormat.COLOR_RANGE_LIMITED)
            setInteger(MediaFormat.KEY_COLOR_TRANSFER, MediaFormat.COLOR_TRANSFER_SDR_VIDEO)
        }
        var config = ByteArray(0)
        enc.setCallback(object : MediaCodec.Callback() {
            override fun onInputBufferAvailable(c: MediaCodec, index: Int) = Unit
            override fun onOutputFormatChanged(c: MediaCodec, f: MediaFormat) = Unit
            override fun onError(c: MediaCodec, e: MediaCodec.CodecException) {
                if (gen == generation) fail("Encoder: ${e.message}")
            }

            override fun onOutputBufferAvailable(c: MediaCodec, index: Int, info: MediaCodec.BufferInfo) {
                if (gen != generation) return
                val data = ByteArray(info.size)
                c.getOutputBuffer(index)?.apply { position(info.offset); get(data) }
                c.releaseOutputBuffer(index, false)
                val isKey = info.flags and MediaCodec.BUFFER_FLAG_KEY_FRAME != 0
                when {
                    info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG != 0 -> config = data
                    // Every keyframe carries SPS/PPS so the PC can start decoding at any of them.
                    isKey -> onVideo(true, info.presentationTimeUs, config + data)
                    data.isNotEmpty() -> onVideo(false, info.presentationTimeUs, data)
                }
            }
        }, handler)
        enc.configure(format, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
        surface = enc.createInputSurface()
        enc.start()
        bitrate = rate
        paused = false
    }

    private fun startSession(d: CameraDevice, gen: Int) {
        val config = SessionConfiguration(
            SessionConfiguration.SESSION_REGULAR,
            listOf(OutputConfiguration(surface!!).apply { physical?.let(::setPhysicalCameraId) }),
            handler::post,
            object : CameraCaptureSession.StateCallback() {
                override fun onConfigured(s: CameraCaptureSession) {
                    if (gen != generation) return
                    session = s
                    guarded {
                        want?.let(::update)
                        onError(null)
                    }
                }

                override fun onConfigureFailed(s: CameraCaptureSession) {
                    if (gen == generation) fail("This camera rejected the resolution")
                }
            },
        )
        // Passing the request up front lets the HAL pick the right frame rate mode.
        want?.let { config.sessionParameters = request(d, it) }
        d.createCaptureSession(config)
    }

    private fun update(s: JSONObject) {
        val d = device ?: return
        val active = session ?: return
        try {
            active.setRepeatingRequest(request(d, s), capture, handler)
        } catch (e: CameraAccessException) {
            fail(e.message ?: "Camera lost")
        }
    }

    private val capture = object : CameraCaptureSession.CaptureCallback() {
        private var n = 0
        override fun onCaptureCompleted(s: CameraCaptureSession, r: CaptureRequest, result: TotalCaptureResult) {
            if (n++ % 10 != 0) return
            live = JSONObject()
                .put("iso", result.get(CaptureResult.SENSOR_SENSITIVITY) ?: 0)
                .put("exposure_ns", result.get(CaptureResult.SENSOR_EXPOSURE_TIME) ?: 0L)
                .put("focus", (result.get(CaptureResult.LENS_FOCUS_DISTANCE) ?: 0f).toDouble())
        }
    }

    private fun request(d: CameraDevice, s: JSONObject): CaptureRequest {
        val c = chars!!
        val fps = s.getInt("fps")
        return d.createCaptureRequest(CameraDevice.TEMPLATE_RECORD).apply {
            addTarget(surface!!)
            fpsRange(c, fps, s.getBoolean("low_light_fps"))?.let { set(CaptureRequest.CONTROL_AE_TARGET_FPS_RANGE, it) }
            val zoom = c.zoomRange().clamp(s.getDouble("zoom").toFloat())
            // Android 10 zooms by cropping the sensor; later versions do that behind the zoom ratio.
            val crop = if (Build.VERSION.SDK_INT >= 30) 1f else zoom
            if (Build.VERSION.SDK_INT >= 30) {
                if (c.get(CameraCharacteristics.CONTROL_ZOOM_RATIO_RANGE) != null) set(CaptureRequest.CONTROL_ZOOM_RATIO, zoom)
            } else {
                val a = c.get(CameraCharacteristics.SENSOR_INFO_ACTIVE_ARRAY_SIZE)!!
                val (w, h) = (a.width() / zoom).toInt() to (a.height() / zoom).toInt()
                val (x, y) = (a.width() - w) / 2 to (a.height() - h) / 2
                set(CaptureRequest.SCALER_CROP_REGION, Rect(x, y, x + w, y + h))
            }

            val iso = c.get(CameraCharacteristics.SENSOR_INFO_SENSITIVITY_RANGE)
            val exposure = c.get(CameraCharacteristics.SENSOR_INFO_EXPOSURE_TIME_RANGE)
            if (!s.getBoolean("auto_exposure") && c.has(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES_MANUAL_SENSOR) && iso != null && exposure != null) {
                val frame = 1_000_000_000L / fps
                set(CaptureRequest.CONTROL_AE_MODE, CaptureRequest.CONTROL_AE_MODE_OFF)
                set(CaptureRequest.SENSOR_SENSITIVITY, iso.clamp(s.getInt("iso")))
                set(CaptureRequest.SENSOR_EXPOSURE_TIME, exposure.clamp(minOf(s.getLong("exposure_ns"), frame)))
                set(CaptureRequest.SENSOR_FRAME_DURATION, frame)
            } else {
                set(CaptureRequest.CONTROL_AE_MODE, CaptureRequest.CONTROL_AE_MODE_ON)
                set(CaptureRequest.CONTROL_AE_LOCK, s.getBoolean("exposure_lock"))
                c.get(CameraCharacteristics.CONTROL_AE_COMPENSATION_RANGE)?.let {
                    set(CaptureRequest.CONTROL_AE_EXPOSURE_COMPENSATION, it.clamp(s.getInt("ev")))
                }
            }

            val minFocus = c.get(CameraCharacteristics.LENS_INFO_MINIMUM_FOCUS_DISTANCE) ?: 0f
            if (minFocus > 0f) {
                if (s.getBoolean("auto_focus")) {
                    set(CaptureRequest.CONTROL_AF_MODE, CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_VIDEO)
                } else {
                    set(CaptureRequest.CONTROL_AF_MODE, CaptureRequest.CONTROL_AF_MODE_OFF)
                    set(CaptureRequest.LENS_FOCUS_DISTANCE, s.getDouble("focus").toFloat().coerceIn(0f, minFocus))
                }
            }
            s.optJSONArray("meter_point")?.let { p ->
                val region = arrayOf(meterRegion(c, p.getDouble(0), p.getDouble(1), s.getInt("width"), s.getInt("height"), crop))
                if ((c.get(CameraCharacteristics.CONTROL_MAX_REGIONS_AF) ?: 0) > 0) set(CaptureRequest.CONTROL_AF_REGIONS, region)
                if ((c.get(CameraCharacteristics.CONTROL_MAX_REGIONS_AE) ?: 0) > 0) set(CaptureRequest.CONTROL_AE_REGIONS, region)
            }

            pick(c, CameraCharacteristics.CONTROL_AWB_AVAILABLE_MODES, CaptureRequest.CONTROL_AWB_MODE, s.getInt("white_balance"))
            set(CaptureRequest.CONTROL_AWB_LOCK, s.getBoolean("white_balance_lock"))
            pick(c, CameraCharacteristics.CONTROL_AVAILABLE_VIDEO_STABILIZATION_MODES, CaptureRequest.CONTROL_VIDEO_STABILIZATION_MODE, s.getInt("stabilization"))
            pick(c, CameraCharacteristics.NOISE_REDUCTION_AVAILABLE_NOISE_REDUCTION_MODES, CaptureRequest.NOISE_REDUCTION_MODE, s.getInt("noise_reduction"))
            pick(c, CameraCharacteristics.EDGE_AVAILABLE_EDGE_MODES, CaptureRequest.EDGE_MODE, s.getInt("sharpening"))
            pick(c, CameraCharacteristics.CONTROL_AE_AVAILABLE_ANTIBANDING_MODES, CaptureRequest.CONTROL_AE_ANTIBANDING_MODE, s.getInt("antibanding"))
            pick(c, CameraCharacteristics.CONTROL_AVAILABLE_EFFECTS, CaptureRequest.CONTROL_EFFECT_MODE, s.getInt("effect"))

            val torch = s.getInt("torch")
            if (torch > 0 && c.get(CameraCharacteristics.FLASH_INFO_AVAILABLE) == true) {
                set(CaptureRequest.FLASH_MODE, CaptureRequest.FLASH_MODE_TORCH)
                val max = c.torchLevels()
                if (Build.VERSION.SDK_INT >= 35 && max > 1) set(CaptureRequest.FLASH_STRENGTH_LEVEL, torch.coerceAtMost(max))
            }
        }.build()
    }

    /** Capability list the PC builds its whole UI from. */
    fun cameras() = JSONArray().apply {
        val enc = MediaCodec.createEncoderByType(AVC)
        val video = try { enc.codecInfo.getCapabilitiesForType(AVC).videoCapabilities!! } finally { enc.release() }
        for (id in cameraIds()) {
            val c = manager.getCameraCharacteristics(id)
            val map = c.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP) ?: continue
            val rates = c.get(CameraCharacteristics.CONTROL_AE_AVAILABLE_TARGET_FPS_RANGES)!!.map { it.upper }.distinct().sorted()
            val sizes = JSONArray()
            map.getOutputSizes(MediaCodec::class.java).orEmpty()
                .filter { it.width in 640..3840 && it.width % 2 == 0 && it.height % 2 == 0 }
                .filter { s -> listOf(16.0 / 9, 4.0 / 3).any { abs(s.width.toDouble() / s.height - it) < 0.02 } }
                .sortedByDescending { it.width * it.height }
                .forEach { size ->
                    val shortest = map.getOutputMinFrameDuration(MediaCodec::class.java, size)
                    val fps = rates.filter {
                        (shortest == 0L || it <= 1_000_000_000.0 / shortest + 0.5) &&
                            video.areSizeAndRateSupported(size.width, size.height, it.toDouble())
                    }
                    if (fps.isNotEmpty()) sizes.put(JSONObject().put("w", size.width).put("h", size.height).put("fps", JSONArray(fps)))
                }
            if (sizes.length() == 0) continue
            // Unlisted small ones are depth or macro helpers, not usable lenses.
            if (id !in manager.cameraIdList && sizes.getJSONObject(0).getInt("w") < 1920) continue
            val manual = c.has(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES_MANUAL_SENSOR)
            put(
                JSONObject()
                    .put("id", id)
                    .put("front", c.isFront())
                    .put("focal_mm", equivalentFocal(c))
                    .put("sizes", sizes)
                    .put("zoom", c.zoomRange().json())
                    .put("ev", c.get(CameraCharacteristics.CONTROL_AE_COMPENSATION_RANGE).json() ?: JSONArray(listOf(0, 0)))
                    .put("ev_step", c.get(CameraCharacteristics.CONTROL_AE_COMPENSATION_STEP)?.toDouble() ?: 0.0)
                    .put("iso", c.get(CameraCharacteristics.SENSOR_INFO_SENSITIVITY_RANGE).takeIf { manual }.json())
                    .put("exposure_ns", c.get(CameraCharacteristics.SENSOR_INFO_EXPOSURE_TIME_RANGE).takeIf { manual }.json())
                    .put("min_focus", (c.get(CameraCharacteristics.LENS_INFO_MINIMUM_FOCUS_DISTANCE) ?: 0f).toDouble())
                    .put("torch_levels", c.torchLevels())
                    .put("white_balance", c.modes(CameraCharacteristics.CONTROL_AWB_AVAILABLE_MODES))
                    .put("stabilization", c.modes(CameraCharacteristics.CONTROL_AVAILABLE_VIDEO_STABILIZATION_MODES))
                    .put("noise_reduction", c.modes(CameraCharacteristics.NOISE_REDUCTION_AVAILABLE_NOISE_REDUCTION_MODES))
                    .put("sharpening", c.modes(CameraCharacteristics.EDGE_AVAILABLE_EDGE_MODES))
                    .put("antibanding", c.modes(CameraCharacteristics.CONTROL_AE_AVAILABLE_ANTIBANDING_MODES))
                    .put("effect", c.modes(CameraCharacteristics.CONTROL_AVAILABLE_EFFECTS)),
            )
        }
    }

    /** Listed cameras, plus lenses some vendors leave out of the list but still let apps open. */
    private fun cameraIds(): List<String> {
        val listed = manager.cameraIdList.toList()
        val hidden = (0..9).map(Int::toString).filter { it !in listed }.filter { id ->
            runCatching {
                val c = manager.getCameraCharacteristics(id)
                c.has(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES_BACKWARD_COMPATIBLE)
            }.getOrDefault(false)
        }
        return listed + hidden
    }
}

private fun CameraCharacteristics.isFront() = get(CameraCharacteristics.LENS_FACING) == CameraCharacteristics.LENS_FACING_FRONT

private fun CameraCharacteristics.has(capability: Int) =
    get(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES)?.contains(capability) == true

private fun CameraCharacteristics.modes(key: CameraCharacteristics.Key<IntArray>) = JSONArray(get(key)?.toList() ?: emptyList<Int>())

private fun CameraCharacteristics.zoomRange(): Range<Float> =
    (if (Build.VERSION.SDK_INT >= 30) get(CameraCharacteristics.CONTROL_ZOOM_RATIO_RANGE) else null)
        ?: Range(1f, maxOf(1f, get(CameraCharacteristics.SCALER_AVAILABLE_MAX_DIGITAL_ZOOM) ?: 1f))

private fun CameraCharacteristics.torchLevels(): Int = when {
    get(CameraCharacteristics.FLASH_INFO_AVAILABLE) != true -> 0
    Build.VERSION.SDK_INT >= 35 -> get(CameraCharacteristics.FLASH_TORCH_STRENGTH_MAX_LEVEL) ?: 1
    else -> 1
}

private fun <T : Comparable<T>> Range<T>?.json() = this?.let { JSONArray(listOf(it.lower, it.upper)) }

private fun CaptureRequest.Builder.pick(
    c: CameraCharacteristics, available: CameraCharacteristics.Key<IntArray>, key: CaptureRequest.Key<Int>, mode: Int,
) {
    if (c.get(available)?.contains(mode) == true) set(key, mode)
}

/** Fixed rate by default; with [flexible] the widest range, so exposure can lengthen in the dark. */
private fun fpsRange(c: CameraCharacteristics, fps: Int, flexible: Boolean): Range<Int>? {
    val ranges = c.get(CameraCharacteristics.CONTROL_AE_AVAILABLE_TARGET_FPS_RANGES)!!.filter { it.upper == fps }
    return if (flexible) ranges.minByOrNull { it.lower } else ranges.maxByOrNull { it.lower }
}

private fun equivalentFocal(c: CameraCharacteristics): Int {
    val focal = c.get(CameraCharacteristics.LENS_INFO_AVAILABLE_FOCAL_LENGTHS)?.firstOrNull() ?: return 0
    val sensor = c.get(CameraCharacteristics.SENSOR_INFO_PHYSICAL_SIZE) ?: return 0
    return (focal * 43.27 / Math.hypot(sensor.width.toDouble(), sensor.height.toDouble())).toInt()
}

/** [x], [y] are 0..1 in the encoded frame, which is a centre crop of the sensor's active array. */
private fun meterRegion(c: CameraCharacteristics, x: Double, y: Double, w: Int, h: Int, crop: Float): MeteringRectangle {
    val a: Rect = c.get(CameraCharacteristics.SENSOR_INFO_ACTIVE_ARRAY_SIZE)!!
    val scale = minOf(a.width().toDouble() / w, a.height().toDouble() / h) / crop
    val half = (a.width() * 0.05 / crop).toInt()
    val cx = a.width() / 2 + ((x - 0.5) * w * scale).toInt()
    val cy = a.height() / 2 + ((y - 0.5) * h * scale).toInt()
    val left = (cx - half).coerceIn(0, a.width() - 2 * half - 1)
    val top = (cy - half).coerceIn(0, a.height() - 2 * half - 1)
    return MeteringRectangle(left, top, 2 * half, 2 * half, MeteringRectangle.METERING_WEIGHT_MAX)
}
