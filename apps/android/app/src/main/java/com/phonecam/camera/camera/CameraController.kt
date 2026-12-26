package com.phonecam.camera.camera

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Rect
import android.hardware.camera2.CameraCaptureSession
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraConstrainedHighSpeedCaptureSession
import android.hardware.camera2.CameraDevice
import android.hardware.camera2.CameraManager
import android.hardware.camera2.CaptureRequest
import android.hardware.camera2.CaptureResult
import android.hardware.camera2.TotalCaptureResult
import android.hardware.camera2.params.ColorSpaceTransform
import android.hardware.camera2.params.MeteringRectangle
import android.hardware.camera2.params.OutputConfiguration
import android.hardware.camera2.params.RggbChannelVector
import android.hardware.camera2.params.SessionConfiguration
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.os.Looper
import android.os.SystemClock
import android.util.Log
import android.util.Range
import android.util.Size
import android.view.Surface
import android.graphics.SurfaceTexture
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

/** Physical lens classification for rear multi-camera systems. */
enum class LensType(val displayName: String, val defaultZoom: Float) {
    ULTRA_WIDE("Ultra-Wide", 0.5f),
    WIDE("Main Wide", 1.0f),
    TELEPHOTO("Telephoto", 2.0f),
    FRONT("Front", 1.0f);
}

/** Describes an individual physical lens identified on the device. */
data class PhysicalLens(
    val id: String,
    val type: LensType,
    val focalLengthMm: Float?,
    val focalLength35mmEquiv: Float?,
    val zoomFactor: Float = type.defaultZoom,
    val isFront: Boolean = type == LensType.FRONT,
)

/** Describes RGB channel gains for manual white balance. */
data class ColorGains(
    val red: Float,
    val greenEven: Float,
    val greenOdd: Float,
    val blue: Float,
) {
    fun toRggbVector(): RggbChannelVector = RggbChannelVector(red, greenEven, greenOdd, blue)
}

/** A manual-exposure request after fallback + range clamping (either may be null). */
data class ManualExposureValues(
    val exposureTimeNs: Long?,
    val sensitivityIso: Int?,
)

/**
 * A metering rectangle in sensor active-array coordinates, right/bottom
 * exclusive. Plain ints (not `android.graphics.Rect`) so the tap geometry
 * is unit-testable on the JVM.
 */
data class SensorMeteringRect(
    val left: Int,
    val top: Int,
    val right: Int,
    val bottom: Int,
) {
    val width: Int get() = right - left
    val height: Int get() = bottom - top

    fun toMeteringRectangle(): MeteringRectangle =
        MeteringRectangle(left, top, width, height, MeteringRectangle.METERING_WEIGHT_MAX)
}

/**
 * Camera2 capture into a Surface.
 *
 * Camera2 rather than CameraX because the encoder needs its own input Surface as
 * a session target. CameraX's `VideoCapture` drives its own `Recorder` and does
 * not expose a raw encoder Surface, and routing frames through an intermediate
 * `SurfaceTexture` would add a GPU copy to every frame on the latency-critical
 * path (PRD §46, §47).
 *
 * Capability-based configuration is preserved: the requested size and frame rate
 * are matched against what this camera actually advertises, and a substitution is
 * reported rather than failing (PRD §13, Rule 5, Rule 6).
 */
class CameraController(private val context: Context) {

    private val cameraManager = context.getSystemService(Context.CAMERA_SERVICE) as CameraManager
    private val characteristicsCache = ConcurrentHashMap<String, CameraCharacteristics>()

    init {
        runCatching {
            for (id in cameraManager.cameraIdList) {
                runCatching { cameraManager.getCameraCharacteristics(id) }
                    .getOrNull()
                    ?.let { characteristicsCache[id] = it }
            }
        }
    }

    private fun getCharacteristics(cameraId: String): CameraCharacteristics? {
        characteristicsCache[cameraId]?.let { return it }
        var delayMs = 50L
        for (attempt in 0 until 6) {
            val result = runCatching { cameraManager.getCameraCharacteristics(cameraId) }
                .onFailure { Log.w(TAG, "camera $cameraId characteristics attempt $attempt failed", it) }
                .getOrNull()
            if (result != null) {
                characteristicsCache[cameraId] = result
                return result
            }
            SystemClock.sleep(delayMs)
            delayMs = (delayMs * 2).coerceAtMost(250L)
        }
        return null
    }

    private var thread: HandlerThread? = null
    private var handler: Handler? = null
    private var device: CameraDevice? = null
    private var session: CameraCaptureSession? = null
    private var requestBuilder: CaptureRequest.Builder? = null
    @Volatile
    private var closeLatch: CountDownLatch? = null
    @Volatile
    private var cameraGeneration = 0L

    /**
     * The on-screen viewfinder surface, if the UI has one attached.
     *
     * Held here rather than passed once, so that a viewfinder appearing or
     * disappearing while a stream is live is handled by rebuilding the capture
     * session instead of restarting the stream.
     */
    @Volatile
    private var previewSurface: Surface? = null

    /** The live session's parameters, kept so it can be rebuilt for a new output. */
    private var sessionRequest: SessionRequest? = null

    /**
     * What is needed to build the capture session.
     *
     * Retained because the set of outputs can change while the camera stays open:
     * the user scrolling the viewfinder into view must not cost them the stream.
     */
    private data class SessionRequest(
        val targetSurface: Surface,
        val targetSize: Size,
        val resolved: ResolvedVideoConfig,
        val onError: (String) -> Unit,
    )

    @Volatile
    private var torchEnabled = false
    @Volatile
    private var zoom = 1f
    @Volatile
    private var exposureCompensation = 0
    @Volatile
    private var whiteBalanceKelvin: Int? = null
    @Volatile
    private var manualFocusDistance: Float? = null
    @Volatile
    private var lastCameraId: String? = null
    private var activeCharacteristics: CameraCharacteristics? = null

    /**
     * Requested manual exposure time (ns) / sensitivity (ISO), or null per
     * dimension for "not requested". Stored raw as requested; every value
     * actually written to a request is first clamped to the active camera's
     * [CameraCharacteristics.SENSOR_INFO_EXPOSURE_TIME_RANGE] /
     * [CameraCharacteristics.SENSOR_INFO_SENSITIVITY_RANGE] (see
     * [resolvedManualExposure]), so an out-of-range request can never reach
     * the HAL unclamped. Both null means auto exposure.
     */
    @Volatile
    private var manualExposureTimeNs: Long? = null
    @Volatile
    private var manualSensitivityIso: Int? = null

    @Volatile
    private var aeLocked = false

    @Volatile
    private var afLocked = false

    /** Tap-to-focus metering regions in sensor coordinates, kept across rebuilds. */
    @Volatile
    private var tapAfRegion: SensorMeteringRect? = null

    @Volatile
    private var tapAeRegion: SensorMeteringRect? = null

    @Volatile private var remoteAf = false
    @Volatile private var remoteAe = false
    @Volatile private var tapPriorityUntil = 0L

    /** Latest focus distance / exposure / sensitivity reported by the HAL. */
    @Volatile
    private var lastFocusDistance: Float? = null

    @Volatile
    private var lastExposureTimeNs: Long? = null

    @Volatile
    private var lastSensitivityIso: Int? = null

    /** Latest active physical camera id reported by `CaptureResult.LOGICAL_MULTI_CAMERA_ACTIVE_PHYSICAL_ID`. */
    @Volatile
    private var activePhysicalCameraId: String? = null

    /**
     * Records the HAL-reported 3A values every capture. These feed the two
     * places that need the camera's current truth instead of a guess: filling
     * the unspecified dimension of a manual-exposure request (copy the last
     * auto result, then override one dimension), and AF lock (freeze at the
     * currently reported focus distance).
     */
    private val captureCallback = object : CameraCaptureSession.CaptureCallback() {
        override fun onCaptureCompleted(
            session: CameraCaptureSession,
            request: CaptureRequest,
            result: TotalCaptureResult,
        ) {
            result.get(CaptureResult.LENS_FOCUS_DISTANCE)?.let { lastFocusDistance = it }
            result.get(CaptureResult.SENSOR_EXPOSURE_TIME)?.let { lastExposureTimeNs = it }
            result.get(CaptureResult.SENSOR_SENSITIVITY)?.let { lastSensitivityIso = it }
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                result.get(CaptureResult.LOGICAL_MULTI_CAMERA_ACTIVE_PHYSICAL_ID)?.let {
                    activePhysicalCameraId = it
                }
            }
        }
    }

    /** Stored exposure compensation in clamped AE steps (see [setExposure]). */
    val currentExposure: Int
        get() = exposureCompensation

    val currentWhiteBalance: Int?
        get() = whiteBalanceKelvin

    val currentFocusDistance: Float?
        get() = manualFocusDistance

    /** Requested manual exposure time in ns, or null when auto. */
    val currentManualExposureTimeNs: Long?
        get() = manualExposureTimeNs

    /** Requested manual sensitivity (ISO), or null when auto. */
    val currentManualSensitivityIso: Int?
        get() = manualSensitivityIso

    val isAeLocked: Boolean
        get() = aeLocked

    val isAfLocked: Boolean
        get() = afLocked

    /**
     * Active physical camera id reported by [CaptureResult.LOGICAL_MULTI_CAMERA_ACTIVE_PHYSICAL_ID],
     * falling back to the logical device id (and then the most recently started
     * camera), or null before the first start. This avoids picking an arbitrary
     * entry from `physicalCameraIds`.
     */
    val currentCameraId: String?
        get() = activePhysicalCameraId ?: device?.id ?: lastCameraId

    @Volatile
    private var activeConfig: ResolvedVideoConfig? = null

    /** The size the camera is really producing, which may differ from the request. */
    val resolvedConfig: ResolvedVideoConfig?
        get() = activeConfig

    /** True when the live capture session is a constrained high-speed session. */
    val isHighSpeedSession: Boolean
        get() = session is CameraConstrainedHighSpeedCaptureSession

    /**
     * True when pro controls are locked by a constrained high-speed (60 fps)
     * session. The HAL rejects the non-high-speed ISP keys there (exposure
     * compensation, white-balance gains, antibanding — see
     * [shouldApplyNonHighSpeedIspKeys]), so EV/WB/antibanding requested in
     * that state are stored and deferred to the next normal session, not
     * applied. Anything presenting control state must say so instead of
     * showing them as active. Focus keys are not on the rejected list and
     * keep applying in a high-speed session.
     */
    val proControlsLockedByHighSpeed: Boolean
        get() = isHighSpeedSession

    /**
     * Sizes this camera can capture at exact 60 fps in a constrained high-speed session.
     * Only includes sizes with an actual `upper == 60` high-speed range (never 120/240 fps slow-mo).
     */
    fun highSpeedSizes(cameraId: String): List<Pair<Int, Int>> {
        val map = getCharacteristics(cameraId)
            ?.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP) ?: return emptyList()
        val sizes = map.highSpeedVideoSizes ?: return emptyList()
        return sizes
            .filter { size ->
                runCatching { map.getHighSpeedVideoFpsRangesFor(size)?.any { it.upper == 60 } == true }
                    .getOrDefault(false)
            }
            .map { if (it.width >= it.height) it.width to it.height else it.height to it.width }
            .distinct()
    }

    /**
     * True when normal AE ranges support 60 fps AND (when [targetSize] is supplied)
     * `getOutputMinFrameDuration(targetSize) <= 17_000_000` ns (so 4K@30 lenses don't
     * falsely request normal-AE 60 fps).
     */
    fun supportsNormalAe60(cameraId: String, targetSize: Size? = null): Boolean {
        val characteristics = getCharacteristics(cameraId) ?: return false
        val ranges = characteristics.get(CameraCharacteristics.CONTROL_AE_AVAILABLE_TARGET_FPS_RANGES)
            ?: return false
        val aeMax = ranges.maxOfOrNull { it.upper } ?: return false
        if (aeMax < 60) return false
        val map = characteristics.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP) ?: return false
        if (targetSize != null) {
            val durationNs = CameraCapabilityProbe.minFrameDurationForSize(map, targetSize.width, targetSize.height)
            return supportsNormalAe60ForDuration(aeMax, durationNs)
        }
        val sizes = supportedSizes(cameraId)
        if (sizes.isEmpty()) return false
        return sizes.any { (w, h) ->
            val durationNs = CameraCapabilityProbe.minFrameDurationForSize(map, w, h)
            supportsNormalAe60ForDuration(aeMax, durationNs)
        }
    }

    /** Landscape-normalised sizes on [cameraId] whose minFrameDuration supports normal-AE 60 fps. */
    fun normalAe60Sizes(cameraId: String): List<Pair<Int, Int>> {
        val characteristics = getCharacteristics(cameraId) ?: return emptyList()
        val ranges = characteristics.get(CameraCharacteristics.CONTROL_AE_AVAILABLE_TARGET_FPS_RANGES)
            ?: return emptyList()
        val aeMax = ranges.maxOfOrNull { it.upper } ?: return emptyList()
        if (aeMax < 60) return emptyList()
        val map = characteristics.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP) ?: return emptyList()
        return supportedSizes(cameraId).filter { (w, h) ->
            val durationNs = CameraCapabilityProbe.minFrameDurationForSize(map, w, h)
            supportsNormalAe60ForDuration(aeMax, durationNs)
        }
    }

    /**
     * Resolves [supportsNormalAe60] for a requested resolution string (using the nearest
     * supported size when explicit, or falling back to per-size checks for `"auto"`).
     */
    fun supportsNormalAe60ForResolution(
        cameraId: String,
        requestedResolution: String?,
        sizes: List<Pair<Int, Int>> = supportedSizes(cameraId),
    ): Boolean {
        val parsed = requestedResolution?.let { VideoPreset.parseResolution(it) }
        if (parsed != null && sizes.isNotEmpty()) {
            val nearest = VideoConfigResolver.nearestSize(
                maxOf(parsed.first, parsed.second),
                minOf(parsed.first, parsed.second),
                sizes,
            )
            return supportsNormalAe60(cameraId, Size(nearest.first, nearest.second))
        }
        return supportsNormalAe60(cameraId, targetSize = null)
    }

    /** True when [cameraId] can attempt a 60 fps high-speed session at [targetSize]. */
    fun canAttemptHighSpeed60(cameraId: String, targetSize: Size, hasValidPreview: Boolean): Boolean {
        val characteristics = getCharacteristics(cameraId) ?: return false
        if (selectHighSpeedRange(characteristics, targetSize, attachPreview = hasValidPreview) != null) {
            return true
        }
        return selectHighSpeedRange(characteristics, targetSize, attachPreview = false) != null
    }

    /** Verified per-size maximum FPS map (`"WxH" -> maxFps`) for [cameraId]. */
    fun resolutionMaxFps(cameraId: String): Map<String, Int> {
        val characteristics = getCharacteristics(cameraId) ?: return emptyMap()
        val map = characteristics.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP) ?: return emptyMap()
        val aeMax = characteristics.get(CameraCharacteristics.CONTROL_AE_AVAILABLE_TARGET_FPS_RANGES)
            ?.maxOfOrNull { it.upper } ?: 30
        val out = linkedMapOf<String, Int>()
        for ((w, h) in supportedSizes(cameraId)) {
            val durationNs = CameraCapabilityProbe.minFrameDurationForSize(map, w, h)
            val hsPairs = CameraCapabilityProbe.highSpeedRangesForSize(map, w, h)
            out["${w}x$h"] = CameraCapabilityProbe.computeMaxFpsForSize(durationNs, aeMax, hsPairs)
        }
        return out
    }

    /**
     * Frame rates this camera genuinely supports (via normal AE ranges and verified per-size max FPS).
     */
    fun supportedFrameRates(cameraId: String): List<Int> {
        val characteristics = getCharacteristics(cameraId) ?: return emptyList()
        val ranges = characteristics.get(CameraCharacteristics.CONTROL_AE_AVAILABLE_TARGET_FPS_RANGES)
        val aePairs = ranges?.map { it.lower to it.upper } ?: emptyList()
        val perSizeMax = resolutionMaxFps(cameraId)
        return CameraCapabilityProbe.computeSupportedFrameRates(aePairs, perSizeMax)
    }
    /** Output sizes for encoder surfaces, with fallbacks across MediaRecorder,
     * generic Surface, and SurfaceTexture classes to capture actual supported sizes (including 4K). */
    private fun outputSizes(map: android.hardware.camera2.params.StreamConfigurationMap): Array<Size> {
        val recorderSizes = map.getOutputSizes(android.media.MediaRecorder::class.java) ?: emptyArray()
        val surfaceSizes = map.getOutputSizes(Surface::class.java) ?: emptyArray()
        val textureSizes = map.getOutputSizes(SurfaceTexture::class.java) ?: emptyArray()
        val all = (recorderSizes + surfaceSizes + textureSizes).distinctBy { it.width to it.height }
        return if (all.isNotEmpty()) all.toTypedArray() else (map.getOutputSizes(SurfaceTexture::class.java) ?: emptyArray())
    }

    /** Output sizes this camera can stream, largest first, landscape-normalised. */
    fun supportedSizes(cameraId: String): List<Pair<Int, Int>> {
        val characteristics = getCharacteristics(cameraId) ?: return emptyList()
        val map = characteristics.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP)
            ?: return emptyList()
        return outputSizes(map)
            .filter { it.width >= 320 && it.height >= 240 }
            .map { if (it.width >= it.height) it.width to it.height else it.height to it.width }
            .filter { (width, height) -> width <= MAX_VIDEO_WIDTH && height <= MAX_VIDEO_HEIGHT }
            .distinct()
            .sortedByDescending { it.first.toLong() * it.second }
    }


    /**
     * Opens [cameraId] and starts streaming into [targetSurface].
     *
     * Returns the configuration that was actually applied, including any
     * substitution the device forced.
     */
    @SuppressLint("MissingPermission")
    fun start(
        cameraId: String,
        targetSurface: Surface,
        requestedResolution: String?,
        requestedFps: Int?,
        requestedBitrate: Int?,
        onStarted: (ResolvedVideoConfig) -> Unit,
        onError: (String) -> Unit,
        /**
         * An optional second output the frames are mirrored to.
         *
         * This is the on-screen viewfinder. It is deliberately part of the same
         * capture session as the encoder rather than a second camera open: two
         * sessions on one camera would halve the frame rate and, on many devices,
         * refuse to open at all. Preview is also the reason a user can tell the
         * camera is working before a PC is involved.
         */
        previewSurface: Surface? = null,
        /**
         * Keep the camera handler thread alive across teardown and reconfiguration.
         */
        keepThread: Boolean = true,
    ) {
        if (keepThread && thread != null) {
            closeDevice()
        } else {
            stop()
        }
        if (lastCameraId != null && lastCameraId != cameraId) {
            torchEnabled = false
            zoom = 1f
        }
        lastCameraId = cameraId
        this.previewSurface = previewSurface

        val characteristics = getCharacteristics(cameraId) ?: run {
            onError("This camera isn't available on your phone.")
            return
        }
        activeCharacteristics = characteristics

        val sizes = supportedSizes(cameraId)
        val fps = supportedFrameRates(cameraId)
        val perSizeMaxFps = resolutionMaxFps(cameraId)
        val hsSizes = highSpeedSizes(cameraId)
        val normalAeSizes = normalAe60Sizes(cameraId)
        val resolved = VideoConfigResolver.resolve(
            requestedResolution = requestedResolution,
            requestedFps = requestedFps,
            requestedBitrate = requestedBitrate,
            supportedSizes = sizes,
            supportedFps = fps,
            highSpeedSizes = hsSizes,
            supportsNormalAe60 = supportsNormalAe60ForResolution(cameraId, requestedResolution, sizes),
            resolutionMaxFps = perSizeMaxFps,
            normalAe60Sizes = normalAeSizes,
        )
        activeConfig = resolved

        val map = characteristics.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP)
        val normalAe60ForResolved = supportsNormalAe60(cameraId, Size(resolved.width, resolved.height))
        val useHighSpeedSizeMatch = !normalAe60ForResolved && resolved.fps >= 60
        val highSpeedExact = if (useHighSpeedSizeMatch) {
            map?.highSpeedVideoSizes?.firstOrNull { size ->
                size.width == resolved.width && size.height == resolved.height
            } ?: map?.highSpeedVideoSizes?.firstOrNull { size ->
                size.width == resolved.height && size.height == resolved.width
            }
        } else {
            null
        }
        val exact = highSpeedExact ?: map?.let { outputSizes(it) }?.firstOrNull { size ->
            (size.width == resolved.width && size.height == resolved.height) ||
                (size.width == resolved.height && size.height == resolved.width)
        }
        val targetSize = exact ?: Size(resolved.width, resolved.height)

        val generation = cameraGeneration
        startThread()

        var inUseRetries = 0
        val callback = object : CameraDevice.StateCallback() {
            override fun onOpened(camera: CameraDevice) {
                if (generation != cameraGeneration) {
                    closeLatch?.countDown()
                    camera.close()
                    return
                }
                inUseRetries = 0
                closeLatch = CountDownLatch(1)
                device = camera
                createSession(
                    camera,
                    targetSurface,
                    targetSize,
                    resolved,
                    onStarted,
                    onError,
                    this@CameraController.previewSurface,
                    generation,
                )
            }

            override fun onClosed(camera: CameraDevice) {
                closeLatch?.countDown()
            }

            override fun onDisconnected(camera: CameraDevice) {
                camera.close()
                if (generation != cameraGeneration) {
                    closeLatch?.countDown()
                    return
                }
                device = null
                closeLatch?.countDown()
                onError("The camera was disconnected. Unplugging the phone or another app taking the camera can cause this.")
            }

            override fun onError(camera: CameraDevice, error: Int) {
                camera.close()
                if (generation != cameraGeneration) {
                    closeLatch?.countDown()
                    return
                }
                device = null
                closeLatch?.countDown()
                if ((error == ERROR_CAMERA_IN_USE || error == ERROR_MAX_CAMERAS_IN_USE) &&
                    generation == cameraGeneration &&
                    inUseRetries < MAX_IN_USE_RETRIES
                ) {
                    inUseRetries++
                    val backoffMs = minOf(200L * inUseRetries, MAX_IN_USE_BACKOFF_MS)
                    // Under rapid camera switching or start/stop toggles, Camera2 HAL may still be
                    // completing the close of the previous camera instance. Bounded retry with backoff.
                    handler?.postDelayed({
                        if (generation == cameraGeneration && device == null) {
                            try {
                                cameraManager.openCamera(cameraId, this, handler)
                            } catch (_: Throwable) {
                                onError("Your camera is being used by another app. Close the other camera app and retry.")
                            }
                        }
                    }, backoffMs)
                    return
                }
                val message = when (error) {
                    ERROR_CAMERA_IN_USE, ERROR_MAX_CAMERAS_IN_USE ->
                        "Your camera is being used by another app. Close the other camera app and retry."
                    ERROR_CAMERA_DISABLED ->
                        "The camera is disabled by a device policy on this phone."
                    ERROR_CAMERA_DEVICE ->
                        "The camera reported a hardware error. Try restarting the phone."
                    else ->
                        "Couldn't open the camera. Close any other camera app and retry."
                }
                onError(message)
            }
        }

        try {
            cameraManager.openCamera(cameraId, callback, handler)
        } catch (t: Throwable) {
            Log.e(TAG, "openCamera failed", t)
            onError("Couldn't open the camera. Close any other camera app and retry.")
        }
    }

    /**
     * Chooses the optimal AE target FPS range for [targetFps].
     *
     * Prioritizes exact fixed ranges (e.g. [30, 30] or [60, 60]) so the sensor
     * maintains a rock-solid framerate without dropping to 15 FPS during motion
     * or indoor lighting. Falls back to variable ranges only if the sensor
     * does not support a fixed target rate.
     */
    internal fun selectFpsRange(characteristics: CameraCharacteristics, targetFps: Int): Range<Int> {
        val ranges = characteristics.get(CameraCharacteristics.CONTROL_AE_AVAILABLE_TARGET_FPS_RANGES) ?: emptyArray()
        val pairs = ranges.map { (it.lower ?: 0) to (it.upper ?: 0) }
        val chosen = selectFpsRangeFromPairs(pairs, targetFps)
        return Range(chosen.first, chosen.second)
    }

    /**
     * Frame rate range for a constrained high-speed session.
     *
     * Respects Camera2's single-surface contract:
     * - When [attachPreview] is false (single encoder surface), ONLY fixed `[60, 60]` is valid.
     * - When [attachPreview] is true (matching preview + encoder surface), `[30, 60]` is also valid.
     * - Never selects 120/240 fps slow-motion ranges for a 60 fps encoder; returns `null` so
     *   the caller falls back honestly to 30 fps.
     */
    private fun selectHighSpeedRange(
        characteristics: CameraCharacteristics,
        size: Size,
        attachPreview: Boolean,
    ): Range<Int>? {
        val map = characteristics.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP) ?: return null
        val pairs = CameraCapabilityProbe.highSpeedRangesForSize(map, size.width, size.height)
        val chosen = selectHighSpeedRangeFromPairs(pairs, attachPreview = attachPreview) ?: return null
        return Range(chosen.first, chosen.second)
    }

    /**
     * Re-applies a modified request to the live session.
     *
     * A high speed session throws on `setRepeatingRequest`; it only takes a burst.
     * Torch and zoom are the two controls that rebuild the request mid-stream, so
     * they go through here rather than calling the session directly.
     */
    private fun applyRequest(builder: CaptureRequest.Builder) {
        val current = session ?: return
        runCatching {
            if (current is CameraConstrainedHighSpeedCaptureSession) {
                current.setRepeatingBurst(
                    current.createHighSpeedRequestList(builder.build()),
                    captureCallback,
                    handler,
                )
            } else {
                current.setRepeatingRequest(builder.build(), captureCallback, handler)
            }
        }.onFailure { Log.w(TAG, "applyRequest rejected by camera session: ${it.message}") }
    }

    @Volatile
    private var configuredAntibanding: String = "auto"

    /** Re-applies the requested antibanding mode without tearing down the session. */
    fun setAntibandingMode(mode: String) {
        configuredAntibanding = mode.lowercase()
        if (isHighSpeedSession) {
            Log.i(
                TAG,
                "Antibanding deferred: constrained 60fps high-speed session cannot apply antibanding; " +
                    "stored mode '$configuredAntibanding' applies in a normal session",
            )
            return
        }
        val builder = requestBuilder ?: return
        val characteristics = device?.id?.let { getCharacteristics(it) } ?: return
        val targetMode = resolveAntibandingMode(characteristics, configuredAntibanding)
        runCatching {
            builder.set(CaptureRequest.CONTROL_AE_ANTIBANDING_MODE, targetMode)
            applyRequest(builder)
            Log.i(TAG, "Applied antibanding mode: $configuredAntibanding ($targetMode)")
        }.onFailure { Log.d(TAG, "antibanding change rejected: ${it.javaClass.simpleName}") }
    }

    /**
     * Resolves antibanding mode based on user preference and hardware support.
     * AUTO dynamically detects 50 Hz vs 60 Hz flicker, while 50 Hz and 60 Hz lock to AC mains frequency.
     */
    internal fun resolveAntibandingMode(characteristics: CameraCharacteristics, requested: String): Int {
        val modes = characteristics.get(CameraCharacteristics.CONTROL_AE_AVAILABLE_ANTIBANDING_MODES) ?: intArrayOf()
        return when (requested.lowercase()) {
            "50hz", "50" -> if (modes.contains(CaptureRequest.CONTROL_AE_ANTIBANDING_MODE_50HZ)) {
                CaptureRequest.CONTROL_AE_ANTIBANDING_MODE_50HZ
            } else if (modes.contains(CaptureRequest.CONTROL_AE_ANTIBANDING_MODE_AUTO)) {
                CaptureRequest.CONTROL_AE_ANTIBANDING_MODE_AUTO
            } else CaptureRequest.CONTROL_AE_ANTIBANDING_MODE_OFF

            "60hz", "60" -> if (modes.contains(CaptureRequest.CONTROL_AE_ANTIBANDING_MODE_60HZ)) {
                CaptureRequest.CONTROL_AE_ANTIBANDING_MODE_60HZ
            } else if (modes.contains(CaptureRequest.CONTROL_AE_ANTIBANDING_MODE_AUTO)) {
                CaptureRequest.CONTROL_AE_ANTIBANDING_MODE_AUTO
            } else CaptureRequest.CONTROL_AE_ANTIBANDING_MODE_OFF

            "off" -> CaptureRequest.CONTROL_AE_ANTIBANDING_MODE_OFF

            else -> when {
                modes.contains(CaptureRequest.CONTROL_AE_ANTIBANDING_MODE_AUTO) -> CaptureRequest.CONTROL_AE_ANTIBANDING_MODE_AUTO
                modes.contains(CaptureRequest.CONTROL_AE_ANTIBANDING_MODE_50HZ) -> CaptureRequest.CONTROL_AE_ANTIBANDING_MODE_50HZ
                modes.contains(CaptureRequest.CONTROL_AE_ANTIBANDING_MODE_60HZ) -> CaptureRequest.CONTROL_AE_ANTIBANDING_MODE_60HZ
                else -> CaptureRequest.CONTROL_AE_ANTIBANDING_MODE_OFF
            }
        }
    }


    /**
     * Safely selects autofocus mode based on camera capabilities.
     * Prioritizes CONTINUOUS_PICTURE over CONTINUOUS_VIDEO, falling back to AUTO, then OFF.
     * CONTINUOUS_PICTURE is far more responsive and locks sharp focus on subjects and human faces.
     */
    internal fun selectAfMode(characteristics: CameraCharacteristics): Int {
        val modes = characteristics.get(CameraCharacteristics.CONTROL_AF_AVAILABLE_MODES) ?: intArrayOf()
        return selectAfModeFromModes(modes)
    }

    /**
     * Selects optimal noise reduction mode.
     * When [preferFast] is true (`>= 60` fps), uses FAST to avoid ISP throttling.
     */
    internal fun resolveNoiseReductionMode(
        characteristics: CameraCharacteristics,
        preferFast: Boolean = false,
    ): Int? {
        val modes = characteristics.get(CameraCharacteristics.NOISE_REDUCTION_AVAILABLE_NOISE_REDUCTION_MODES) ?: intArrayOf()
        return resolveNoiseReductionModeFromModes(modes, preferFast = preferFast)
    }

    /**
     * Selects optimal edge enhancement mode.
     * When [preferFast] is true (`>= 60` fps), uses FAST to avoid ISP throttling.
     */
    internal fun resolveEdgeMode(
        characteristics: CameraCharacteristics,
        preferFast: Boolean = false,
    ): Int? {
        val modes = characteristics.get(CameraCharacteristics.EDGE_AVAILABLE_EDGE_MODES) ?: intArrayOf()
        return resolveEdgeModeFromModes(modes, preferFast = preferFast)
    }

    /**
     * Selects optimal hot pixel correction mode.
     * When [preferFast] is true (`>= 60` fps), uses FAST to avoid ISP throttling.
     */
    internal fun resolveHotPixelMode(
        characteristics: CameraCharacteristics,
        preferFast: Boolean = false,
    ): Int? {
        val modes = characteristics.get(CameraCharacteristics.HOT_PIXEL_AVAILABLE_HOT_PIXEL_MODES) ?: intArrayOf()
        return resolveHotPixelModeFromModes(modes, preferFast = preferFast)
    }

    /**
     * Selects hardware face detection mode: FULL if supported, falling back to SIMPLE.
     * Instructs camera ISP to automatically route autofocus and autoexposure to detected human faces.
     */
    internal fun resolveFaceDetectMode(characteristics: CameraCharacteristics): Int? {
        val modes = characteristics.get(CameraCharacteristics.STATISTICS_INFO_AVAILABLE_FACE_DETECT_MODES) ?: intArrayOf()
        return resolveFaceDetectModeFromModes(modes)
    }

    private fun createSession(
        camera: CameraDevice,
        targetSurface: Surface,
        targetSize: Size,
        resolved: ResolvedVideoConfig,
        onStarted: (ResolvedVideoConfig) -> Unit,
        onError: (String) -> Unit,
        previewSurface: Surface?,
        generation: Long,
        allowHighSpeed: Boolean = true,
    ) {
        try {
            if (generation != cameraGeneration) return
            // Kept so the session can be rebuilt around a viewfinder that appears
            // later, without reopening the camera.
            sessionRequest = SessionRequest(targetSurface, targetSize, resolved, onError)

            val characteristics = getCharacteristics(camera.id)
            val afMode = characteristics?.let { selectAfMode(it) } ?: CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_PICTURE
            val antibandingMode = characteristics?.let { resolveAntibandingMode(it, configuredAntibanding) }
                ?: resolveAntibandingModeFallback(configuredAntibanding)
            val hasValidPreview = previewSurface != null && previewSurface.isValid

            // Verify normal AE 60 fps against BOTH AE ranges AND per-size minFrameDuration <= 16_666_667 ns.
            val streamMap = characteristics?.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP)
            val hasNormalAe60 = supportsNormalAe60(camera.id, targetSize)
            val canUseHighSpeed = allowHighSpeed &&
                !hasNormalAe60 &&
                resolved.fps >= 60 &&
                characteristics != null &&
                streamMap?.highSpeedVideoSizes?.any { size ->
                    (size.width == targetSize.width && size.height == targetSize.height) ||
                        (size.width == targetSize.height && size.height == targetSize.width)
                } == true

            // Constrained high-speed contract:
            // 1. Try dual-surface [60, 60] (or [30, 60] when [60, 60] absent) cleanly when preview is valid.
            // 2. If dual-surface fails onConfigureFailed, retry high-speed encoder-only [60, 60].
            // 3. Otherwise fall back honestly to 30 fps regular session.
            var effectiveResolved = resolved
            var highSpeed = false
            var attachPreview = hasValidPreview
            var fpsRange: Range<Int>

            if (canUseHighSpeed) {
                val chosenHsRange = selectHighSpeedRange(characteristics!!, targetSize, attachPreview = hasValidPreview)
                if (chosenHsRange != null) {
                    highSpeed = true
                    attachPreview = hasValidPreview
                    fpsRange = chosenHsRange
                    effectiveResolved = resolved.copy(fpsMode = ResolvedVideoConfig.FPS_MODE_HIGH_SPEED)
                } else {
                    val singleSurfaceRange = if (hasValidPreview) {
                        selectHighSpeedRange(characteristics, targetSize, attachPreview = false)
                    } else {
                        null
                    }
                    if (singleSurfaceRange != null) {
                        highSpeed = true
                        attachPreview = false
                        fpsRange = singleSurfaceRange
                        effectiveResolved = resolved.copy(fpsMode = ResolvedVideoConfig.FPS_MODE_HIGH_SPEED)
                    } else {
                        val fallbackFps = resolved.fps.coerceAtMost(30)
                        Log.w(
                            TAG,
                            "no valid 60 fps high-speed range for ${targetSize.width}x${targetSize.height} " +
                                "(preview=$hasValidPreview); falling back honestly to ${fallbackFps}fps",
                        )
                        effectiveResolved = resolved.copy(
                            fps = fallbackFps,
                            substituted = true,
                            fpsMode = ResolvedVideoConfig.FPS_MODE_FALLBACK,
                            notice = "60 fps isn't supported at ${targetSize.width}x${targetSize.height} on this camera. Using $fallbackFps fps instead.",
                        )
                        fpsRange = selectFpsRange(characteristics, fallbackFps)
                    }
                }
            } else if (resolved.fps >= 60 && !hasNormalAe60) {
                val fallbackFps = resolved.fps.coerceAtMost(30)
                Log.w(
                    TAG,
                    "60 fps unavailable for ${targetSize.width}x${targetSize.height} via normal AE or high-speed; " +
                        "falling back honestly to ${fallbackFps}fps",
                )
                effectiveResolved = resolved.copy(
                    fps = fallbackFps,
                    substituted = true,
                    fpsMode = ResolvedVideoConfig.FPS_MODE_FALLBACK,
                    notice = "60 fps isn't supported at ${targetSize.width}x${targetSize.height} on this camera. Using $fallbackFps fps instead.",
                )
                fpsRange = characteristics?.let { selectFpsRange(it, fallbackFps) } ?: Range(fallbackFps, fallbackFps)
            } else {
                effectiveResolved = resolved.copy(
                    fpsMode = if (resolved.fpsMode == ResolvedVideoConfig.FPS_MODE_FALLBACK) {
                        ResolvedVideoConfig.FPS_MODE_FALLBACK
                    } else {
                        ResolvedVideoConfig.FPS_MODE_NORMAL_AE
                    },
                )
                fpsRange = characteristics?.let { selectFpsRange(it, effectiveResolved.fps) }
                    ?: Range(effectiveResolved.fps, effectiveResolved.fps)
            }
            activeConfig = effectiveResolved
            sessionRequest = SessionRequest(targetSurface, targetSize, effectiveResolved, onError)

            val preferFastIsp = effectiveResolved.fps >= 60

            // Manual exposure is resolved (and clamped to this camera's
            // ranges) once per session build. A constrained high-speed
            // session rejects the sensor keys, so a manual request there is
            // deferred exactly like EV/WB: stored, applied in the next normal
            // session. Antibanding below is untouched by this: the configured
            // mode is still resolved and set in the non-high-speed block.
            val manualResolved = if (!highSpeed && characteristics != null) {
                resolvedManualExposure(characteristics)
            } else {
                null
            }
            if ((manualExposureTimeNs != null || manualSensitivityIso != null) && manualResolved == null) {
                Log.w(
                    TAG,
                    "Manual exposure unavailable on camera ${camera.id} " +
                        "(no MANUAL_SENSOR capability or no sensor ranges); keeping auto exposure",
                )
            }

            val builder = camera.createCaptureRequest(CameraDevice.TEMPLATE_RECORD).apply {
                addTarget(targetSurface)
                // The viewfinder is a second output of the same request. Adding it
                // to the repeating request rather than opening a second session is
                // what keeps preview and encode on the same frames: the user sees
                // exactly what the PC receives, with no extra camera open.
                if (attachPreview) previewSurface?.let { addTarget(it) }
                set(CaptureRequest.CONTROL_MODE, CaptureRequest.CONTROL_MODE_AUTO)
                if (manualFocusDistance != null) {
                    set(CaptureRequest.CONTROL_AF_MODE, CaptureRequest.CONTROL_AF_MODE_OFF)
                    val maxFocus = characteristics?.get(CameraCharacteristics.LENS_INFO_MINIMUM_FOCUS_DISTANCE) ?: 10f
                    val clamped = manualFocusDistance!!.coerceIn(0f, maxFocus)
                    set(CaptureRequest.LENS_FOCUS_DISTANCE, clamped)
                } else if (afLocked && lastFocusDistance != null) {
                    // AF lock across a session rebuild: freeze at the focus
                    // distance the HAL last reported, instead of letting the
                    // fresh session hunt again.
                    set(CaptureRequest.CONTROL_AF_MODE, CaptureRequest.CONTROL_AF_MODE_OFF)
                    val maxFocus = characteristics?.get(CameraCharacteristics.LENS_INFO_MINIMUM_FOCUS_DISTANCE) ?: 10f
                    set(CaptureRequest.LENS_FOCUS_DISTANCE, lastFocusDistance!!.coerceIn(0f, maxFocus))
                    set(CaptureRequest.CONTROL_AF_TRIGGER, CaptureRequest.CONTROL_AF_TRIGGER_IDLE)
                } else {
                    set(CaptureRequest.CONTROL_AF_MODE, afMode)
                    if (afLocked) {
                        set(CaptureRequest.CONTROL_AF_TRIGGER, CaptureRequest.CONTROL_AF_TRIGGER_IDLE)
                    }
                }
                // Tap-to-focus metering areas survive session rebuilds. With
                // a manual focus distance the AF region is inert (AF OFF)
                // and the AE region still meters that area under auto AE.
                tapAfRegion?.let { set(CaptureRequest.CONTROL_AF_REGIONS, arrayOf(it.toMeteringRectangle())) }
                tapAeRegion?.let { set(CaptureRequest.CONTROL_AE_REGIONS, arrayOf(it.toMeteringRectangle())) }
                set(
                    CaptureRequest.CONTROL_AE_TARGET_FPS_RANGE,
                    // `selectFpsRange` / `selectHighSpeedRange` prefer fixed `[fps, fps]` when the
                    // sensor supports it (falling back to the narrowest variable range covering
                    // `fps`), keeping frame pacing steady at the requested rate.
                    fpsRange,
                )
                // Manual exposure (Camera2 contract): SENSOR_EXPOSURE_TIME /
                // SENSOR_SENSITIVITY are only effective with AE OFF, and the
                // values here are already clamped to the sensor ranges.
                if (manualResolved != null) {
                    set(CaptureRequest.CONTROL_AE_MODE, CaptureRequest.CONTROL_AE_MODE_OFF)
                    manualResolved.exposureTimeNs?.let { set(CaptureRequest.SENSOR_EXPOSURE_TIME, it) }
                    manualResolved.sensitivityIso?.let { set(CaptureRequest.SENSOR_SENSITIVITY, it) }
                } else {
                    set(CaptureRequest.CONTROL_AE_MODE, CaptureRequest.CONTROL_AE_MODE_ON)
                }
                if (torchEnabled) {
                    set(CaptureRequest.FLASH_MODE, CaptureRequest.FLASH_MODE_TORCH)
                }
                if (shouldApplyNonHighSpeedIspKeys(highSpeed)) {
                    if (exposureCompensation != 0) {
                        val expRange = characteristics?.get(CameraCharacteristics.CONTROL_AE_COMPENSATION_RANGE)
                        val clamped = if (expRange != null) exposureCompensation.coerceIn(expRange.lower, expRange.upper) else exposureCompensation
                        set(CaptureRequest.CONTROL_AE_EXPOSURE_COMPENSATION, clamped)
                    }
                    // AE lock is meaningless under manual exposure (AE is OFF
                    // there); it takes effect again when auto is restored.
                    if (aeLocked && manualResolved == null) {
                        set(CaptureRequest.CONTROL_AE_LOCK, true)
                    }
                    // Anti-banding at 50 Hz: the mains frequency here is 50 Hz, and
                    // without this the camera's exposure beats against the lamps.
                    // The visible symptom is a band rolling through the picture, and
                    // the second-order one is AE hunting to compensate, which makes
                    // every frame's brightness differ and reads as flicker. AUTO is
                    // used when the device will decide for itself.
                    set(
                        CaptureRequest.CONTROL_AE_ANTIBANDING_MODE,
                        antibandingMode,
                    )
                    if (whiteBalanceKelvin != null) {
                        set(CaptureRequest.CONTROL_AWB_MODE, CaptureRequest.CONTROL_AWB_MODE_OFF)
                        set(CaptureRequest.COLOR_CORRECTION_MODE, CaptureRequest.COLOR_CORRECTION_MODE_TRANSFORM_MATRIX)
                        set(CaptureRequest.COLOR_CORRECTION_TRANSFORM, identityColorTransform())
                        set(CaptureRequest.COLOR_CORRECTION_GAINS, kelvinToRggb(whiteBalanceKelvin!!))
                    } else {
                        set(CaptureRequest.CONTROL_AWB_MODE, CaptureRequest.CONTROL_AWB_MODE_AUTO)
                    }
                    set(CaptureRequest.CONTROL_VIDEO_STABILIZATION_MODE, CaptureRequest.CONTROL_VIDEO_STABILIZATION_MODE_OFF)
                    // At >= 60 fps, prefer FAST ISP modes instead of HIGH_QUALITY so the ISP never throttles below 60 fps.
                    if (characteristics != null) {
                        resolveNoiseReductionMode(characteristics, preferFast = preferFastIsp)?.let { mode ->
                            set(CaptureRequest.NOISE_REDUCTION_MODE, mode)
                        }
                        resolveEdgeMode(characteristics, preferFast = preferFastIsp)?.let { mode ->
                            set(CaptureRequest.EDGE_MODE, mode)
                        }
                        resolveHotPixelMode(characteristics, preferFast = preferFastIsp)?.let { mode ->
                            set(CaptureRequest.HOT_PIXEL_MODE, mode)
                        }
                        // Hardware face detection: route ISP AF/AE to user's face in front of camera
                        resolveFaceDetectMode(characteristics)?.let { mode ->
                            set(CaptureRequest.STATISTICS_FACE_DETECT_MODE, mode)
                        }
                    }
                }
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R && characteristics != null) {
                    val zoomRange = characteristics.get(CameraCharacteristics.CONTROL_ZOOM_RATIO_RANGE)
                    if (zoomRange != null) {
                        val clamped = zoom.coerceIn(zoomRange.lower, zoomRange.upper)
                        set(CaptureRequest.CONTROL_ZOOM_RATIO, clamped)
                    } else if (zoom > 1f) {
                        computeCropRect(characteristics, zoom)?.let { crop ->
                            set(CaptureRequest.SCALER_CROP_REGION, crop)
                        }
                    }
                } else if (zoom > 1f && characteristics != null) {
                    computeCropRect(characteristics, zoom)?.let { crop ->
                        set(CaptureRequest.SCALER_CROP_REGION, crop)
                    }
                }
            }
            requestBuilder = builder

            val surfaces = buildList {
                add(targetSurface)
                if (attachPreview) previewSurface?.let { add(it) }
            }
            val outputs = surfaces.map { OutputConfiguration(it) }
            // The executor must hold the handler this session was built on, not
            // read the field at call time.
            //
            // `stop()` clears `handler` and quits the thread, and Camera2 still
            // delivers the session's `onClosed` afterwards. Reading the field
            // there meant `handler?.post(...)` became a no-op, so the callback
            // was silently dropped and Camera2 logged "sending message to a
            // Handler on a dead thread" on every teardown. Capturing the handler
            // keeps the callbacks addressed to the looper that owns them; once
            // that looper has quit the post is rejected inside the message
            // queue rather than dereferencing a field another thread just nulled.
            val sessionHandler = handler
            val callbackExecutor = java.util.concurrent.Executor { command ->
                if (sessionHandler == null) {
                    // No looper to run on: run inline rather than losing the
                    // callback. Camera2 requires every callback to be delivered.
                    command.run()
                } else {
                    sessionHandler.post(command)
                }
            }

            val stateCallback = object : CameraCaptureSession.StateCallback() {
                override fun onConfigured(configured: CameraCaptureSession) {
                    if (generation != cameraGeneration) {
                        configured.close()
                        return
                    }
                    session = configured
                    try {
                        if (highSpeed) {
                            // A high speed session only accepts the burst API, and
                            // the burst must be built by the session itself.
                            val speed = configured as CameraConstrainedHighSpeedCaptureSession
                            speed.setRepeatingBurst(
                                speed.createHighSpeedRequestList(builder.build()),
                                captureCallback,
                                handler,
                            )
                        } else {
                            configured.setRepeatingRequest(builder.build(), captureCallback, handler)
                        }
                        Log.i(
                            TAG,
                            "streaming ${targetSize.width}x${targetSize.height}@${effectiveResolved.fps} " +
                                "(${effectiveResolved.bitrate}bps, fpsRange=$fpsRange, highSpeed=$highSpeed, mode=${effectiveResolved.fpsMode}, preview=$attachPreview) " +
                                "camera=${camera.id}",
                        )
                        onStarted(effectiveResolved)
                    } catch (t: Throwable) {
                        Log.e(TAG, "setRepeatingRequest failed", t)
                        onError("The camera started but the video stream didn't. Try stopping and starting again.")
                    }
                }

                override fun onConfigureFailed(configured: CameraCaptureSession) {
                    if (highSpeed && attachPreview) {
                        Log.w(TAG, "high-speed session failed with preview surface for ${targetSize.width}x${targetSize.height}; retrying high-speed encoder-only")
                        createSession(
                            camera = camera,
                            targetSurface = targetSurface,
                            targetSize = targetSize,
                            resolved = effectiveResolved,
                            onStarted = onStarted,
                            onError = onError,
                            previewSurface = null,
                            generation = generation,
                            allowHighSpeed = true,
                        )
                        return
                    }
                    if (attachPreview && !highSpeed) {
                        Log.w(TAG, "createCaptureSession failed with preview surface; retrying with encoder target only")
                        createSession(
                            camera = camera,
                            targetSurface = targetSurface,
                            targetSize = targetSize,
                            resolved = effectiveResolved,
                            onStarted = onStarted,
                            onError = onError,
                            previewSurface = null,
                            generation = generation,
                            allowHighSpeed = allowHighSpeed,
                        )
                        return
                    }
                    if (highSpeed) {
                        Log.w(TAG, "constrained high-speed session failed for ${targetSize.width}x${targetSize.height}; falling back to regular session")
                        val fallbackFps = effectiveResolved.fps.coerceAtMost(30)
                        createSession(
                            camera = camera,
                            targetSurface = targetSurface,
                            targetSize = targetSize,
                            resolved = effectiveResolved.copy(
                                fps = fallbackFps,
                                substituted = true,
                                fpsMode = ResolvedVideoConfig.FPS_MODE_FALLBACK,
                                notice = "60 fps high-speed capture isn't supported at ${targetSize.width}x${targetSize.height}. Using $fallbackFps fps instead.",
                            ),
                            onStarted = onStarted,
                            onError = onError,
                            previewSurface = this@CameraController.previewSurface,
                            generation = generation,
                            allowHighSpeed = false,
                        )
                        return
                    }
                    if (generation != cameraGeneration) return
                    onError(
                        "This phone can't stream ${targetSize.width}x${targetSize.height}. " +
                            "Try a lower resolution.",
                    )
                }
            }

            if (highSpeed) {
                try {
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
                        val config = SessionConfiguration(
                            SessionConfiguration.SESSION_HIGH_SPEED,
                            outputs,
                            callbackExecutor,
                            stateCallback,
                        )
                        camera.createCaptureSession(config)
                    } else {
                        @Suppress("DEPRECATION")
                        camera.createConstrainedHighSpeedCaptureSession(surfaces, stateCallback, handler)
                    }
                } catch (hsErr: Throwable) {
                    Log.w(TAG, "high-speed session creation threw ${hsErr.javaClass.simpleName}; falling back to regular session", hsErr)
                    val fallbackFps = effectiveResolved.fps.coerceAtMost(30)
                    createSession(
                        camera = camera,
                        targetSurface = targetSurface,
                        targetSize = targetSize,
                        resolved = effectiveResolved.copy(
                            fps = fallbackFps,
                            substituted = true,
                            fpsMode = ResolvedVideoConfig.FPS_MODE_FALLBACK,
                            notice = "60 fps high-speed capture isn't supported at ${targetSize.width}x${targetSize.height}. Using $fallbackFps fps instead.",
                        ),
                        onStarted = onStarted,
                        onError = onError,
                        previewSurface = this@CameraController.previewSurface,
                        generation = generation,
                        allowHighSpeed = false,
                    )
                }
            } else if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
                val config = SessionConfiguration(
                    SessionConfiguration.SESSION_REGULAR,
                    outputs,
                    callbackExecutor,
                    stateCallback,
                )
                camera.createCaptureSession(config)
            } else {
                @Suppress("DEPRECATION")
                camera.createCaptureSession(surfaces, stateCallback, handler)
            }
        } catch (t: Throwable) {
            Log.e(TAG, "createSession failed", t)
            if (generation != cameraGeneration) return
            onError("Couldn't configure the camera for streaming.")
        }
    }

    /** Torch is a capability-gated control (PRD §22): a phone without a flash ignores it. */
    fun setTorch(enabled: Boolean) {
        Log.i(TAG, "torch request enabled=$enabled at uptimeMs=${android.os.SystemClock.elapsedRealtime()}")
        torchEnabled = enabled
        val builder = requestBuilder ?: return
        runCatching {
            builder.set(CaptureRequest.FLASH_MODE, if (enabled) CaptureRequest.FLASH_MODE_TORCH else CaptureRequest.FLASH_MODE_OFF)
            applyRequest(builder)
        }.onFailure { Log.d(TAG, "torch not supported: ${it.javaClass.simpleName}") }
    }

    private fun computeCropRect(
        characteristics: CameraCharacteristics,
        zoomFactor: Float,
        updateZoom: Boolean = true,
    ): Rect? {
        val maxZoom = characteristics.get(CameraCharacteristics.SCALER_AVAILABLE_MAX_DIGITAL_ZOOM) ?: 1f
        if (maxZoom <= 1.0f) return null
        val clamped = zoomFactor.coerceIn(1f, maxZoom)
        val sensorRect = characteristics.get(CameraCharacteristics.SENSOR_INFO_ACTIVE_ARRAY_SIZE) ?: return null
        if (clamped <= 1.001f) {
            if (updateZoom) zoom = 1f
            return sensorRect
        }
        if (updateZoom) zoom = clamped
        // Bayer CFA (Color Filter Array) and hardware scalers require coordinates aligned to 2 (even numbers)
        val rawWidth = (sensorRect.width() / clamped).toInt().coerceAtLeast(2)
        val rawHeight = (sensorRect.height() / clamped).toInt().coerceAtLeast(2)
        val cropWidth = (rawWidth / 2) * 2
        val cropHeight = (rawHeight / 2) * 2
        val rawLeft = sensorRect.left + (sensorRect.width() - cropWidth) / 2
        val rawTop = sensorRect.top + (sensorRect.height() - cropHeight) / 2
        val left = (rawLeft / 2) * 2
        val top = (rawTop / 2) * 2
        val right = (left + cropWidth).coerceAtMost(sensorRect.right)
        val bottom = (top + cropHeight).coerceAtMost(sensorRect.bottom)
        return Rect(left, top, right, bottom)
    }

    /**
     * Digital zoom via a crop region or Android 11+ zoom ratio.
     *
     * Clamped to the sensor's reported maximum so a request beyond the hardware
     * cannot silently produce an invalid frame or HAL crash.
     */
    fun setZoom(cameraId: String, zoomFactor: Float) {
        val characteristics = getCharacteristics(cameraId) ?: return
        val builder = requestBuilder

        runCatching {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                val zoomRange = characteristics.get(CameraCharacteristics.CONTROL_ZOOM_RATIO_RANGE)
                if (zoomRange != null) {
                    val clamped = zoomFactor.coerceIn(zoomRange.lower, zoomRange.upper)
                    zoom = clamped
                    if (builder != null) {
                        builder.set(CaptureRequest.CONTROL_ZOOM_RATIO, clamped)
                        applyRequest(builder)
                    }
                    return
                }
            }

            val maxZoom = characteristics.get(CameraCharacteristics.SCALER_AVAILABLE_MAX_DIGITAL_ZOOM) ?: 1f
            if (maxZoom <= 1.0f) {
                zoom = 1f
                return
            }

            val crop = computeCropRect(characteristics, zoomFactor) ?: return
            if (builder != null) {
                builder.set(CaptureRequest.SCALER_CROP_REGION, crop)
                applyRequest(builder)
            }
        }.onFailure { Log.d(TAG, "zoom not supported: ${it.javaClass.simpleName}") }
    }

    /**
     * Sets exposure compensation.
     *
     * [compensation] is in whole EV, which is the desktop's unit (its slider
     * is labelled "+2 EV"). [CaptureRequest.CONTROL_AE_EXPOSURE_COMPENSATION]
     * instead counts in steps of
     * [CameraCharacteristics.CONTROL_AE_COMPENSATION_STEP] (commonly 1/3 or
     * 1/2 EV per step), so the request is converted to steps and clamped to
     * [CameraCharacteristics.CONTROL_AE_COMPENSATION_RANGE] before it is
     * stored or applied: what is stored ([currentExposure]) is the clamped
     * step count, i.e. the value that actually takes effect, not the raw
     * request. When the camera characteristics are not available yet the
     * conversion falls back to steps == EV and the session-rebuild path
     * still clamps to the range.
     *
     * In a constrained high-speed session the HAL rejects this key (see
     * [proControlsLockedByHighSpeed]): the clamped value is stored, the
     * deferral is logged, and it applies when the session leaves high-speed
     * mode.
     */
    fun setExposure(compensation: Int) {
        val characteristics = device?.id?.let { getCharacteristics(it) }
        val step = characteristics?.get(CameraCharacteristics.CONTROL_AE_COMPENSATION_STEP)
        val steps = if (step != null) {
            evToAeSteps(compensation, step.numerator, step.denominator)
        } else {
            compensation
        }
        val range = characteristics?.get(CameraCharacteristics.CONTROL_AE_COMPENSATION_RANGE)
        val clamped = if (range != null) clampAeSteps(steps, range.lower, range.upper) else steps
        exposureCompensation = clamped
        if (isHighSpeedSession) {
            Log.i(
                TAG,
                "Exposure deferred: constrained 60fps high-speed session cannot apply EV compensation; " +
                    "stored $clamped steps (requested $compensation EV) apply in a normal session",
            )
            return
        }
        val builder = requestBuilder ?: return
        runCatching {
            builder.set(CaptureRequest.CONTROL_AE_EXPOSURE_COMPENSATION, clamped)
            applyRequest(builder)
            Log.i(TAG, "Applied exposure compensation: $clamped steps (requested $compensation EV)")
        }.onFailure { Log.d(TAG, "setExposure failed: ${it.javaClass.simpleName}") }
    }

    /**
     * Sets manual or auto white balance.
     * When [kelvin] is provided (e.g. 2000K..10000K), sets CONTROL_AWB_MODE to OFF
     * and applies custom color gains via COLOR_CORRECTION_GAINS.
     * When [kelvin] is null, returns CONTROL_AWB_MODE to AUTO.
     */
    fun setWhiteBalance(kelvin: Int?) {
        whiteBalanceKelvin = kelvin
        if (isHighSpeedSession) {
            Log.i(
                TAG,
                "White balance deferred: constrained 60fps high-speed session cannot apply manual WB; " +
                    "stored ${kelvin?.let { "${it}K" } ?: "AUTO"} applies in a normal session",
            )
            return
        }
        val builder = requestBuilder ?: return
        runCatching {
            if (kelvin == null) {
                builder.set(CaptureRequest.CONTROL_AWB_MODE, CaptureRequest.CONTROL_AWB_MODE_AUTO)
                builder.set(CaptureRequest.COLOR_CORRECTION_MODE, CaptureRequest.COLOR_CORRECTION_MODE_FAST)
            } else {
                builder.set(CaptureRequest.CONTROL_AWB_MODE, CaptureRequest.CONTROL_AWB_MODE_OFF)
                builder.set(CaptureRequest.COLOR_CORRECTION_MODE, CaptureRequest.COLOR_CORRECTION_MODE_TRANSFORM_MATRIX)
                builder.set(CaptureRequest.COLOR_CORRECTION_TRANSFORM, identityColorTransform())
                builder.set(CaptureRequest.COLOR_CORRECTION_GAINS, kelvinToRggb(kelvin))
            }
            applyRequest(builder)
            Log.i(TAG, "Applied white balance: ${kelvin?.let { "${it}K" } ?: "AUTO"}")
        }.onFailure { Log.d(TAG, "setWhiteBalance failed: ${it.javaClass.simpleName}") }
    }

    /**
     * Sets manual focus distance in diopters (1 / distance in meters; 0.0f = infinity).
     * When [diopters] is provided, sets CONTROL_AF_MODE to OFF and applies LENS_FOCUS_DISTANCE.
     * When [diopters] is null, returns CONTROL_AF_MODE to CONTINUOUS_PICTURE or best supported AF mode.
     */
    // A START trigger must never enter the repeating request. Continuous video
    // refocuses on its own. Devices advertising only AUTO need a single capture.
    private fun requestAutoScan(builder: CaptureRequest.Builder, mode: Int) {
        val current = session ?: return
        if (!needsAutoScan(mode, isHighSpeedSession, afLocked, manualFocusDistance)) return
        try {
            builder.set(CaptureRequest.CONTROL_AF_TRIGGER, CaptureRequest.CONTROL_AF_TRIGGER_START)
            current.capture(builder.build(), captureCallback, handler)
        } finally {
            builder.set(CaptureRequest.CONTROL_AF_TRIGGER, CaptureRequest.CONTROL_AF_TRIGGER_IDLE)
        }
    }

    fun setFocusDistance(diopters: Float?) {
        // An explicit manual/auto focus request supersedes an AF lock: the
        // lock froze the previous distance, this call sets a new one.
        afLocked = false
        manualFocusDistance = diopters
        val builder = requestBuilder ?: return
        val characteristics = device?.id?.let { getCharacteristics(it) }
        val defaultAfMode = characteristics?.let { selectAfMode(it) } ?: CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_PICTURE
        runCatching {
            if (diopters == null) {
                builder.set(CaptureRequest.CONTROL_AF_MODE, defaultAfMode)
                builder.set(CaptureRequest.LENS_FOCUS_DISTANCE, null)
                if (!isHighSpeedSession && defaultAfMode != CaptureRequest.CONTROL_AF_MODE_OFF) {
                    // Release any prior locked scan before returning to automatic mode.
                    try {
                        builder.set(CaptureRequest.CONTROL_AF_TRIGGER, CaptureRequest.CONTROL_AF_TRIGGER_CANCEL)
                        session?.capture(builder.build(), captureCallback, handler)
                    } finally {
                        builder.set(CaptureRequest.CONTROL_AF_TRIGGER, CaptureRequest.CONTROL_AF_TRIGGER_IDLE)
                        applyRequest(builder)
                    }
                    requestAutoScan(builder, defaultAfMode)
                    return
                }
            } else {
                builder.set(CaptureRequest.CONTROL_AF_MODE, CaptureRequest.CONTROL_AF_MODE_OFF)
                val maxFocus = characteristics?.get(CameraCharacteristics.LENS_INFO_MINIMUM_FOCUS_DISTANCE) ?: 10f
                val clamped = diopters.coerceIn(0f, maxFocus)
                builder.set(CaptureRequest.LENS_FOCUS_DISTANCE, clamped)
            }
            applyRequest(builder)
            Log.i(TAG, "Applied focus distance: ${diopters?.let { "${it} diopters" } ?: "AUTO"}")
        }.onFailure { Log.d(TAG, "setFocusDistance failed: ${it.javaClass.simpleName}") }
    }

    /**
     * Focuses (and meters exposure) at a normalized preview tap.
     *
     * [tapU]/[tapV] are 0..1 within the displayed preview stage, whose
     * aspect ratio follows the active stream (see `CameraPreview`), so no
     * ratio is hardcoded here. The tap is converted through the same
     * rotation model the preview transform uses (mirror, then undo the
     * display rotation, then undo `SENSOR_ORIENTATION`) into sensor
     * active-array coordinates — see [tapNormalizedToSensorRect].
     *
     * The displayed field of view ("frame") is the explicit
     * `SCALER_CROP_REGION` when zoom uses one; under `CONTROL_ZOOM_RATIO`
     * (API 30+) metering coordinates represent the zoomed field of view
     * over the active array, so the frame is the active array itself;
     * otherwise a computed center crop for the current zoom.
     *
     * Regions are only set where the camera advertises them
     * (`CONTROL_MAX_REGIONS_AF/AE > 0`). A tap supersedes an AF lock (the
     * lock froze the old point); with a manual focus distance set, the AF
     * region is inert and only AE metering follows the tap. Returns true
     * when at least one region was applied to the live request.
     */
    fun focusAtPreviewTap(
        tapU: Float,
        tapV: Float,
        displayRotationDegrees: Int,
        mirror: Boolean,
    ): Boolean {
        val cameraId = device?.id ?: return false
        val characteristics = getCharacteristics(cameraId) ?: return false
        val active = characteristics.get(CameraCharacteristics.SENSOR_INFO_ACTIVE_ARRAY_SIZE) ?: return false
        val maxAf = characteristics.get(CameraCharacteristics.CONTROL_MAX_REGIONS_AF) ?: 0
        val maxAe = characteristics.get(CameraCharacteristics.CONTROL_MAX_REGIONS_AE) ?: 0
        if (maxAf <= 0 && maxAe <= 0) {
            Log.i(TAG, "Tap-to-focus unsupported on camera $cameraId (maxRegionsAf=$maxAf maxRegionsAe=$maxAe)")
            return false
        }
        val frame = effectiveMeteringFrame(characteristics, active)
        val rect = tapNormalizedToSensorRect(
            tapU = tapU,
            tapV = tapV,
            mirror = mirror,
            displayRotationDegrees = displayRotationDegrees,
            sensorOrientationDegrees = characteristics.get(CameraCharacteristics.SENSOR_ORIENTATION) ?: 0,
            frameLeft = frame.left,
            frameTop = frame.top,
            frameRight = frame.right,
            frameBottom = frame.bottom,
            activeLeft = active.left,
            activeTop = active.top,
            activeRight = active.right,
            activeBottom = active.bottom,
        )
        tapPriorityUntil = SystemClock.elapsedRealtime() + 3000L
        remoteAf = false
        remoteAe = false
        if (maxAf > 0) tapAfRegion = rect
        if (maxAe > 0) tapAeRegion = rect
        afLocked = false
        // No live request to apply to: the tap was not applied, so say so
        // instead of reporting a success nothing backed up. The stored
        // regions above still take effect at the next session rebuild.
        val builder = requestBuilder ?: return false
        val applied = runCatching {
            if (tapAfRegion != null) {
                builder.set(CaptureRequest.CONTROL_AF_REGIONS, arrayOf(rect.toMeteringRectangle()))
                if (manualFocusDistance == null) {
                    builder.set(CaptureRequest.CONTROL_AF_MODE, selectAfMode(characteristics))
                }
            }
            if (tapAeRegion != null) {
                builder.set(CaptureRequest.CONTROL_AE_REGIONS, arrayOf(rect.toMeteringRectangle()))
            }
            applyRequest(builder)
        }.isSuccess
        Log.i(
            TAG,
            "Tap-to-focus ($tapU,$tapV) -> sensor rect ${rect.left},${rect.top}-${rect.right},${rect.bottom} applied=$applied",
        )
        return applied
    }

    /**
     * Sets (or clears, when [cx] or [cy] is null) a remote person-targeted
     * AF/AE metering region from desktop auto-framing without triggering
     * `CONTROL_AF_TRIGGER_START`, allowing `CONTINUOUS_VIDEO` to converge
     * smoothly. Ignored for AF when [manualFocusDistance] is set.
     */
    fun setRemoteMeteringRegion(
        cx: Float?,
        cy: Float?,
        w: Float?,
        h: Float?,
        autoAe: Boolean = true,
    ): Boolean {
        val cameraId = device?.id ?: return false
        val characteristics = getCharacteristics(cameraId) ?: return false
        val active = characteristics.get(CameraCharacteristics.SENSOR_INFO_ACTIVE_ARRAY_SIZE) ?: return false
        val maxAf = characteristics.get(CameraCharacteristics.CONTROL_MAX_REGIONS_AF) ?: 0
        val maxAe = characteristics.get(CameraCharacteristics.CONTROL_MAX_REGIONS_AE) ?: 0
        val builder = requestBuilder ?: return false
        val clearing = cx == null || cy == null
        if (!clearing && SystemClock.elapsedRealtime() < tapPriorityUntil) return false
        val updateAf = maxAf > 0 && manualFocusDistance == null && !afLocked &&
            (characteristics.get(CameraCharacteristics.LENS_INFO_MINIMUM_FOCUS_DISTANCE) ?: 0f) > 0f
        val updateAe = autoAe && maxAe > 0 && !aeLocked &&
            manualExposureTimeNs == null && manualSensitivityIso == null
        val rect = if (cx != null && cy != null) {
            if (!cx.isFinite() || !cy.isFinite()) return false
            val size = sessionRequest?.targetSize ?: return false
            remoteSensorRect(effectiveMeteringFrame(characteristics, active),
                size.width, size.height, cx, cy, maxOf(w ?: 0.2f, h ?: 0.2f))
        } else null
        val af = if (updateAf) rect else null
        val ae = if (updateAe) rect else null
        // Clearing a remote target must leave a later local tap intact.
        val writeAf = maxAf > 0 && (af != null || remoteAf) && af != tapAfRegion
        val writeAe = maxAe > 0 && (ae != null || remoteAe) && ae != tapAeRegion
        if (!writeAf && !writeAe) return false
        return runCatching {
            if (writeAf) builder.set(CaptureRequest.CONTROL_AF_REGIONS, af?.let { arrayOf(it.toMeteringRectangle()) })
            if (writeAe) builder.set(CaptureRequest.CONTROL_AE_REGIONS, ae?.let { arrayOf(it.toMeteringRectangle()) })
            applyRequest(builder)
            if (writeAf && af != null) requestAutoScan(builder, selectAfMode(characteristics))
            if (writeAf) {
                tapAfRegion = af
                remoteAf = af != null
            }
            if (writeAe) {
                tapAeRegion = ae
                remoteAe = ae != null
            }
        }.isSuccess
    }

    /** The rect of the active array the preview currently shows (see [focusAtPreviewTap]). */
    private fun effectiveMeteringFrame(
        characteristics: CameraCharacteristics,
        active: Rect,
    ): SensorMeteringRect {
        val activeRect = SensorMeteringRect(active.left, active.top, active.right, active.bottom)
        requestBuilder?.get(CaptureRequest.SCALER_CROP_REGION)?.let { crop ->
            return SensorMeteringRect(crop.left, crop.top, crop.right, crop.bottom)
        }
        if (zoom <= 1.001f) return activeRect
        val usesZoomRatio = Build.VERSION.SDK_INT >= Build.VERSION_CODES.R &&
            characteristics.get(CameraCharacteristics.CONTROL_ZOOM_RATIO_RANGE) != null
        if (usesZoomRatio) return activeRect
        return computeCropRect(characteristics, zoom, updateZoom = false)?.let { crop ->
            SensorMeteringRect(crop.left, crop.top, crop.right, crop.bottom)
        } ?: activeRect
    }

    /**
     * Resolves the stored manual exposure against [characteristics]: each
     * dimension falls back to the HAL's last reported value, then is clamped
     * to the sensor range. Returns null when auto exposure is requested, or
     * when neither dimension can be resolved on this camera.
     */
    private fun resolvedManualExposure(characteristics: CameraCharacteristics): ManualExposureValues? {
        if (!supportsManualExposure(characteristics)) return null
        return resolveManualExposure(
            requestedTimeNs = manualExposureTimeNs,
            requestedIso = manualSensitivityIso,
            lastTimeNs = lastExposureTimeNs,
            lastIso = lastSensitivityIso,
            timeRangeNs = characteristics.get(CameraCharacteristics.SENSOR_INFO_EXPOSURE_TIME_RANGE)
                ?.let { it.lower..it.upper },
            isoRange = characteristics.get(CameraCharacteristics.SENSOR_INFO_SENSITIVITY_RANGE)
                ?.let { it.lower..it.upper },
        )
    }

    /** True when this camera advertises manual sensor control per Camera2. */
    internal fun supportsManualExposure(characteristics: CameraCharacteristics): Boolean {
        val caps = characteristics.get(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES)
            ?: return false
        if (!caps.contains(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES_MANUAL_SENSOR)) return false
        return characteristics.get(CameraCharacteristics.SENSOR_INFO_EXPOSURE_TIME_RANGE) != null &&
            characteristics.get(CameraCharacteristics.SENSOR_INFO_SENSITIVITY_RANGE) != null
    }

    /**
     * Sets or clears manual exposure (shutter / ISO).
     *
     * Either dimension may be null: the unspecified dimension keeps the
     * HAL's last reported value (the lock-then-copy procedure Camera2
     * documents for AE-to-manual switches), clamped to the sensor range.
     * Both null restores auto exposure (`CONTROL_AE_MODE_ON`); EV
     * compensation stored via [setExposure] applies again then. A camera
     * without `MANUAL_SENSOR` capability or sensor ranges keeps auto
     * exposure and the request is logged, never passed through raw.
     *
     * In a constrained high-speed session the sensor keys are rejected like
     * the other ISP keys: the request is stored and deferred to the next
     * normal session (see [proControlsLockedByHighSpeed]).
     */
    fun setManualExposure(exposureTimeNs: Long?, sensitivityIso: Int?) {
        manualExposureTimeNs = exposureTimeNs
        manualSensitivityIso = sensitivityIso
        if (isHighSpeedSession) {
            Log.i(
                TAG,
                "Manual exposure deferred: constrained 60fps high-speed session cannot apply sensor keys; " +
                    "stored timeNs=$exposureTimeNs iso=$sensitivityIso applies in a normal session",
            )
            return
        }
        val builder = requestBuilder ?: return
        val characteristics = device?.id?.let { getCharacteristics(it) }
        val resolved = if (exposureTimeNs == null && sensitivityIso == null) {
            null
        } else if (characteristics != null) {
            resolvedManualExposure(characteristics)
        } else {
            null
        }
        if ((exposureTimeNs != null || sensitivityIso != null) && resolved == null) {
            Log.w(
                TAG,
                "Manual exposure unsupported here (timeNs=$exposureTimeNs iso=$sensitivityIso); " +
                    "keeping the current AE mode instead of forwarding unclamped values",
            )
            return
        }
        runCatching {
            if (resolved != null) {
                builder.set(CaptureRequest.CONTROL_AE_MODE, CaptureRequest.CONTROL_AE_MODE_OFF)
                resolved.exposureTimeNs?.let { builder.set(CaptureRequest.SENSOR_EXPOSURE_TIME, it) }
                resolved.sensitivityIso?.let { builder.set(CaptureRequest.SENSOR_SENSITIVITY, it) }
            } else {
                builder.set(CaptureRequest.CONTROL_AE_MODE, CaptureRequest.CONTROL_AE_MODE_ON)
                builder.set(CaptureRequest.SENSOR_EXPOSURE_TIME, null)
                builder.set(CaptureRequest.SENSOR_SENSITIVITY, null)
            }
            applyRequest(builder)
            Log.i(
                TAG,
                "Applied manual exposure: timeNs=${resolved?.exposureTimeNs} iso=${resolved?.sensitivityIso} " +
                    "(requested timeNs=$exposureTimeNs iso=$sensitivityIso)",
            )
        }.onFailure { Log.d(TAG, "setManualExposure failed: ${it.javaClass.simpleName}") }
    }

    /**
     * Locks or unlocks auto exposure ([CaptureRequest.CONTROL_AE_LOCK]).
     * The lock holds the AE algorithm's latest parameters; it is inert while
     * manual exposure is active (AE OFF) and applies again on auto restore.
     * Stored across session rebuilds, like the other pro controls.
     */
    fun setAeLocked(locked: Boolean) {
        aeLocked = locked
        if (isHighSpeedSession) {
            Log.i(TAG, "AE lock deferred: high-speed session; stored locked=$locked applies in a normal session")
            return
        }
        val builder = requestBuilder ?: return
        val characteristics = device?.id?.let { getCharacteristics(it) }
        if (characteristics != null && resolvedManualExposure(characteristics) != null) {
            Log.i(TAG, "AE lock stored (locked=$locked); inert while manual exposure is active")
            return
        }
        runCatching {
            builder.set(CaptureRequest.CONTROL_AE_LOCK, locked)
            applyRequest(builder)
            Log.i(TAG, "Applied AE lock: $locked")
        }.onFailure { Log.d(TAG, "setAeLocked failed: ${it.javaClass.simpleName}") }
    }

    /**
     * Locks or unlocks autofocus.
     *
     * Lock prefers the deterministic freeze: `CONTROL_AF_MODE_OFF` at the
     * focus distance the HAL last reported (or the stored manual distance).
     * Before any result has reported a distance it falls back to the
     * documented trigger sequence — one `CONTROL_AF_TRIGGER_START` capture,
     * then back to `IDLE` — which locks AF where it converges. Unlock
     * cancels the trigger and restores manual distance or the continuous
     * mode this camera would otherwise use, without tearing the session down.
     *
     * In a constrained high-speed session the request is stored and deferred
     * exactly like manual exposure ([setManualExposure]): the persisted lock
     * applies when the session is rebuilt as a normal session, where the
     * builder already freezes AF from the stored [afLocked] state.
     */
    fun setAfLocked(locked: Boolean) {
        afLocked = locked
        if (isHighSpeedSession) {
            Log.i(TAG, "AF lock deferred: high-speed session; stored locked=$locked applies in a normal session")
            return
        }
        val builder = requestBuilder ?: return
        val characteristics = device?.id?.let { getCharacteristics(it) }
        val maxFocus = characteristics?.get(CameraCharacteristics.LENS_INFO_MINIMUM_FOCUS_DISTANCE) ?: 10f
        runCatching {
            if (locked) {
                val dist = lastFocusDistance ?: manualFocusDistance
                if (dist != null) {
                    builder.set(CaptureRequest.CONTROL_AF_MODE, CaptureRequest.CONTROL_AF_MODE_OFF)
                    builder.set(CaptureRequest.LENS_FOCUS_DISTANCE, dist.coerceIn(0f, maxFocus))
                    builder.set(CaptureRequest.CONTROL_AF_TRIGGER, CaptureRequest.CONTROL_AF_TRIGGER_IDLE)
                } else {
                    builder.set(CaptureRequest.CONTROL_AF_TRIGGER, CaptureRequest.CONTROL_AF_TRIGGER_START)
                    applyRequest(builder)
                    builder.set(CaptureRequest.CONTROL_AF_TRIGGER, CaptureRequest.CONTROL_AF_TRIGGER_IDLE)
                }
            } else {
                builder.set(CaptureRequest.CONTROL_AF_TRIGGER, CaptureRequest.CONTROL_AF_TRIGGER_CANCEL)
                if (manualFocusDistance != null) {
                    builder.set(CaptureRequest.CONTROL_AF_MODE, CaptureRequest.CONTROL_AF_MODE_OFF)
                    builder.set(
                        CaptureRequest.LENS_FOCUS_DISTANCE,
                        manualFocusDistance!!.coerceIn(0f, maxFocus),
                    )
                } else {
                    val defaultAfMode = characteristics?.let { selectAfMode(it) }
                        ?: CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_PICTURE
                    builder.set(CaptureRequest.CONTROL_AF_MODE, defaultAfMode)
                }
            }
            applyRequest(builder)
            Log.i(TAG, "Applied AF lock: $locked")
        }.onFailure { Log.d(TAG, "setAfLocked failed: ${it.javaClass.simpleName}") }
    }

    /** Re-applies the requested frame rate without tearing down the session. */
    fun setFrameRate(fps: Int) {
        val builder = requestBuilder ?: return
        val characteristics = device?.id?.let { getCharacteristics(it) }
        val activeSession = session
        val range = if (activeSession is CameraConstrainedHighSpeedCaptureSession && characteristics != null) {
            val size = sessionRequest?.targetSize
            val hasPreview = previewSurface != null && previewSurface!!.isValid
            (if (size != null) selectHighSpeedRange(characteristics, size, attachPreview = hasPreview) else null)
                ?: Range(fps, fps)
        } else {
            characteristics?.let { selectFpsRange(it, fps) } ?: Range(fps, fps)
        }
        runCatching {
            builder.set(CaptureRequest.CONTROL_AE_TARGET_FPS_RANGE, range)
            applyRequest(builder)
        }.onFailure { Log.d(TAG, "fps change rejected: ${it.javaClass.simpleName}") }
    }

    /**
     * Attaches the on-screen viewfinder to the live capture session.
     *
     * Safe to call before a stream starts (the surface is used when the session
     * is built) and while one is running (the session is rebuilt around the extra
     * output). Rebuilding is cheap and keeps the camera open, which matters
     * because closing and reopening it would show a black gap on the phone.
     */
    fun setPreviewSurface(surface: Surface?) {
        if (previewSurface === surface) return
        previewSurface = surface

        val cameraHandler = handler
        val rebuild = Runnable {
            if (this@CameraController.previewSurface !== surface) return@Runnable
            // When attaching a new preview surface while a constrained high-speed session is
            // already running, avoid disrupting the live 60 FPS stream. When `surface == null`
            // (TextureView destroyed / activity backgrounded), we must tear down and recreate
            // the session without the destroyed surface so Camera2 does not write to a dead target.
            if (shouldSkipPreviewSurfaceRebuild(surface, session is CameraConstrainedHighSpeedCaptureSession)) return@Runnable
            val request = sessionRequest ?: return@Runnable
            val camera = device ?: return@Runnable
            // Camera2 does not allow overlapping capture sessions on one device.
            // Close the old output set before creating the replacement; otherwise a
            // TextureView attach/detach can make the HAL report ERROR_CAMERA_DEVICE.
            cameraGeneration++
            runCatching { session?.close() }
            session = null
            // Rebuild around the new output set. `onStarted` is not re-invoked: the
            // stream configuration did not change, only where frames are mirrored.
            createSession(
                camera = camera,
                targetSurface = request.targetSurface,
                targetSize = request.targetSize,
                resolved = request.resolved,
                onStarted = {},
                onError = request.onError,
                previewSurface = surface,
                generation = cameraGeneration,
            )
        }
        if (cameraHandler != null) {
            cameraHandler.post(rebuild)
        } else {
            rebuild.run()
        }
    }

    fun stop() {
        closeDevice()
    }

    fun release() {
        closeDevice()
        stopThread()
    }

    /**
     * Closes the open camera and its capture session, leaving the handler thread
     * running so the next camera can be opened on it.
     *
     * Manual pro controls (EV, WB, Focus) are preserved across camera switches
     * and stream restarts unless explicitly reset.
     */
    private fun closeDevice(awaitClosedMs: Long = CAMERA_CLOSE_TIMEOUT_MS) {
        cameraGeneration++
        val activeDevice = device
        val pendingLatch = if (activeDevice != null) closeLatch else null
        runCatching { session?.close() }
        runCatching { activeDevice?.close() }
        session = null
        device = null
        requestBuilder = null
        activeConfig = null
        sessionRequest = null
        remoteAf = false
        remoteAe = false
        tapAfRegion = null
        tapAeRegion = null
        tapPriorityUntil = 0L
        activePhysicalCameraId = null
        zoom = 1f
        torchEnabled = false
        if (pendingLatch != null && awaitClosedMs > 0L && Looper.myLooper() != thread?.looper) {
            val closed = runCatching { pendingLatch.await(awaitClosedMs, TimeUnit.MILLISECONDS) }.getOrDefault(false)
            if (!closed) {
                Log.w(TAG, "timed out after ${awaitClosedMs}ms awaiting CameraDevice.onClosed")
            }
        }
        closeLatch = null
    }

    val torchState: Boolean
        get() = torchEnabled

    val zoomFactor: Float
        get() = zoom

    private fun startThread() {
        // A switch keeps the thread it already has; see `start(keepThread = true)`.
        if (thread?.isAlive == true && handler != null) return
        stopThread()
        val t = HandlerThread("phonecam-camera").apply { start() }
        thread = t
        handler = Handler(t.looper)
    }

    private fun stopThread() {
        val oldThread = thread
        if (oldThread == null) {
            handler = null
            return
        }
        runCatching {
            oldThread.quitSafely()
            oldThread.join(1000L)
        }.onFailure { Log.w(TAG, "camera thread shutdown did not complete cleanly", it) }
        thread = null
        handler = null
    }

    /**
     * Inspects StreamConfigurationMap and AE ranges for the max FPS achievable
     * at [width]x[height] for [cameraId] (e.g. 60 or 30).
     */
    fun maxFpsForSize(cameraId: String, width: Int, height: Int): Int {
        val characteristics = getCharacteristics(cameraId) ?: return 30
        val map = characteristics.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP) ?: return 30
        val durationNs = CameraCapabilityProbe.minFrameDurationForSize(map, width, height)
        val aeRanges = characteristics.get(CameraCharacteristics.CONTROL_AE_AVAILABLE_TARGET_FPS_RANGES)
        val aeMax = aeRanges?.maxOfOrNull { it.upper } ?: 30
        val hsPairs = CameraCapabilityProbe.highSpeedRangesForSize(map, width, height)
        return CameraCapabilityProbe.computeMaxFpsForSize(durationNs, aeMax, hsPairs)
    }

    companion object {
        const val MAX_VIDEO_WIDTH = 3840
        const val MAX_VIDEO_HEIGHT = 2160
        const val TAG = "CameraController"
        private const val CAMERA_CLOSE_TIMEOUT_MS = 1_500L
        private const val MAX_IN_USE_RETRIES = 10
        private const val MAX_IN_USE_BACKOFF_MS = 2_000L

        /**
         * Constrained high-speed CaptureRequest templates reject non-HS ISP keys on
         * MediaTek/Samsung HALs (`CONTROL_AE_ANTIBANDING_MODE`, `NOISE_REDUCTION_MODE`,
         * `EDGE_MODE`, `HOT_PIXEL_MODE`, `STATISTICS_FACE_DETECT_MODE`, `COLOR_CORRECTION_*`,
         * `CONTROL_AE_EXPOSURE_COMPENSATION`).
         */
        internal fun shouldApplyNonHighSpeedIspKeys(highSpeed: Boolean): Boolean = !highSpeed

        /**
         * Converts a whole-EV exposure request to Camera2 AE compensation
         * steps. One step is `stepNumerator / stepDenominator` EV (the
         * [CameraCharacteristics.CONTROL_AE_COMPENSATION_STEP] rational,
         * commonly 1/3 or 1/2), so `steps = round(ev * denominator / numerator)`.
         * A missing/invalid step (numerator or denominator <= 0) returns [ev]
         * unchanged, preserving the old steps == EV behaviour.
         */
        internal fun evToAeSteps(ev: Int, stepNumerator: Int, stepDenominator: Int): Int {
            if (stepNumerator <= 0 || stepDenominator <= 0) return ev
            return Math.round(ev.toFloat() * stepDenominator.toFloat() / stepNumerator.toFloat())
        }

        /** Clamps an AE-step count to the device's compensation range. */
        internal fun clampAeSteps(steps: Int, lower: Int, upper: Int): Int = steps.coerceIn(lower, upper)

        /** Clamps an exposure time to `[minNs, maxNs]`; a degenerate range passes the value through. */
        internal fun clampExposureTimeNs(requestedNs: Long, minNs: Long, maxNs: Long): Long =
            if (minNs > maxNs) requestedNs else requestedNs.coerceIn(minNs, maxNs)

        /** Clamps an ISO sensitivity to `[minIso, maxIso]`; a degenerate range passes the value through. */
        internal fun clampSensitivityIso(requestedIso: Int, minIso: Int, maxIso: Int): Int =
            if (minIso > maxIso) requestedIso else requestedIso.coerceIn(minIso, maxIso)

        /**
         * Pure manual-exposure resolution: both dimensions unrequested means
         * auto ([ManualExposureValues] null); an unrequested dimension takes
         * the HAL's last reported value; every resolved value is clamped to
         * its sensor range; a dimension whose range the camera does not
         * advertise is dropped instead of forwarded raw. Returns null when
         * nothing can be resolved.
         */
        internal fun resolveManualExposure(
            requestedTimeNs: Long?,
            requestedIso: Int?,
            lastTimeNs: Long?,
            lastIso: Int?,
            timeRangeNs: LongRange?,
            isoRange: IntRange?,
        ): ManualExposureValues? {
            if (requestedTimeNs == null && requestedIso == null) return null
            val timeNs = when {
                timeRangeNs == null -> null
                requestedTimeNs != null -> clampExposureTimeNs(requestedTimeNs, timeRangeNs.first, timeRangeNs.last)
                lastTimeNs != null -> clampExposureTimeNs(lastTimeNs, timeRangeNs.first, timeRangeNs.last)
                else -> null
            }
            val iso = when {
                isoRange == null -> null
                requestedIso != null -> clampSensitivityIso(requestedIso, isoRange.first, isoRange.last)
                lastIso != null -> clampSensitivityIso(lastIso, isoRange.first, isoRange.last)
                else -> null
            }
            if (timeNs == null && iso == null) return null
            return ManualExposureValues(exposureTimeNs = timeNs, sensitivityIso = iso)
        }

        /** Rounds an angle to the nearest quarter turn (0..3 clockwise quarter turns). */
        internal fun quarterTurnsClockwise(degrees: Int): Int {
            val normalized = ((degrees % 360) + 360) % 360
            return ((normalized + 45) / 90) % 4
        }

        /**
         * Rotates normalized (u,v) in [0,1]x[0,1] (x right, y down) clockwise
         * by a multiple of 90 degrees. Quarter-turn permutations: 90 CW maps
         * (u,v) -> (1-v, u); 180 -> (1-u, 1-v); 270 -> (v, 1-u).
         */
        internal fun rotateNormalizedClockwise(u: Float, v: Float, clockwiseDegrees: Int): Pair<Float, Float> =
            when (quarterTurnsClockwise(clockwiseDegrees)) {
                0 -> u to v
                1 -> (1f - v) to u
                2 -> (1f - u) to (1f - v)
                else -> v to (1f - u)
            }

        /**
         * Converts a normalized tap in the displayed preview frame to a
         * metering rect in sensor active-array coordinates.
         *
         * Inverse of the preview pipeline documented in `CameraPreview`
         * (the `TextureView` transform is Mirror * Rotate(-displayRotation)
         * * Scale over a buffer the platform already rotated by
         * `SENSOR_ORIENTATION`): undo the mirror, rotate clockwise by
         * [displayRotationDegrees] (the inverse of the preview's
         * -displayRotation), then clockwise by -[sensorOrientationDegrees].
         * The result is interpreted inside the displayed field of view
         * ([frameLeft]..[frameBottom]: the crop region, or the active array
         * under zoom-ratio metering semantics), centered on the tap, sized
         * [regionFraction] of the frame, even-aligned, and shifted to stay
         * fully inside the active array.
         */
        // Desktop undoes display rotation before sending the raw encoder coordinates.
        // Centre-crop to the stream aspect once. Mirroring only affects display.
        internal fun remoteSensorRect(
            frame: SensorMeteringRect, width: Int, height: Int,
            x: Float, y: Float, fraction: Float,
        ): SensorMeteringRect {
            require(width > 0 && height > 0)
            val cw = minOf(frame.width, (frame.height.toLong() * width / height).toInt()).coerceAtLeast(2)
            val ch = minOf(frame.height, (frame.width.toLong() * height / width).toInt()).coerceAtLeast(2)
            val left = (frame.left + (frame.width - cw) / 2 + 1) and -2
            val top = (frame.top + (frame.height - ch) / 2 + 1) and -2
            val right = (frame.right - (frame.width - cw) / 2) and -2
            val bottom = (frame.bottom - (frame.height - ch) / 2) and -2
            return tapNormalizedToSensorRect(x, y, false, 0, 0,
                left, top, right, bottom, left, top, right, bottom,
                fraction.coerceIn(0.05f, 1f))
        }

        internal fun tapNormalizedToSensorRect(
            tapU: Float,
            tapV: Float,
            mirror: Boolean,
            displayRotationDegrees: Int,
            sensorOrientationDegrees: Int,
            frameLeft: Int,
            frameTop: Int,
            frameRight: Int,
            frameBottom: Int,
            activeLeft: Int,
            activeTop: Int,
            activeRight: Int,
            activeBottom: Int,
            regionFraction: Float = 0.2f,
        ): SensorMeteringRect {
            fun normalizedOr(value: Float, fallback: Float): Float =
                if (value.isFinite()) value.coerceIn(0f, 1f) else fallback

            var u = normalizedOr(tapU, 0.5f)
            val v = normalizedOr(tapV, 0.5f)
            if (mirror) u = 1f - u
            val (afterU, afterV) = rotateNormalizedClockwise(u, v, displayRotationDegrees)
            val (sensorU, sensorV) = rotateNormalizedClockwise(
                afterU,
                afterV,
                -sensorOrientationDegrees,
            )

            val frameWidth = (frameRight - frameLeft).coerceAtLeast(1)
            val frameHeight = (frameBottom - frameTop).coerceAtLeast(1)
            val activeWidth = (activeRight - activeLeft).coerceAtLeast(1)
            val activeHeight = (activeBottom - activeTop).coerceAtLeast(1)
            val fraction = if (regionFraction.isFinite()) regionFraction.coerceIn(0.01f, 1f) else 0.2f

            fun evenSize(frameDim: Int, activeDim: Int): Int {
                var size = ((frameDim * fraction).toInt() / 2) * 2
                size = size.coerceIn(2, activeDim)
                if (size % 2 != 0) size -= 1
                return size.coerceAtLeast(2)
            }

            val width = evenSize(frameWidth, activeWidth)
            val height = evenSize(frameHeight, activeHeight)
            val centerX = frameLeft + sensorU * frameWidth
            val centerY = frameTop + sensorV * frameHeight

            var left = ((centerX - width / 2f).toInt() / 2) * 2
            var top = ((centerY - height / 2f).toInt() / 2) * 2
            left = left.coerceIn(activeLeft, (activeRight - width).coerceAtLeast(activeLeft))
            top = top.coerceIn(activeTop, (activeBottom - height).coerceAtLeast(activeTop))
            return SensorMeteringRect(left = left, top = top, right = left + width, bottom = top + height)
        }

        internal fun supportsNormalAe60ForDuration(aeMaxFps: Int, minFrameDurationNs: Long): Boolean =
            aeMaxFps >= 60 && minFrameDurationNs in 1L..CameraCapabilityProbe.MAX_60FPS_FRAME_DURATION_NS

        private fun identityColorTransform(): ColorSpaceTransform =
            ColorSpaceTransform(intArrayOf(1, 1, 0, 1, 0, 1, 0, 1, 1, 1, 0, 1, 0, 1, 0, 1, 1, 1))

        /**
         * Converts a white-balance Kelvin preset to RGGB channel gains for
         * manual WB (`COLOR_CORRECTION_TRANSFORM` identity +
         * `COLOR_CORRECTION_GAINS`, the Camera2 manual-WB pattern used at the
         * two application sites in this file).
         *
         * D65 daylight (6500 K) is the neutral anchor: gains (1, 1, 1, 1).
         * Below it the illuminant is warm, so only blue rises; above it the
         * illuminant is blue, so only red rises. Green stays at 1.0. The
         * previous curve instead crossed neutral (red == blue) at ~5833 K
         * with both gains above 1 at 5000 K, so a plain daylight preset
         * visibly tinted the picture and pushed channels toward clipping for
         * no reason. The endpoints keep the old curve's ratios
         * (2000 K: blue 2.8x red; 10000 K: red 2.5x blue).
         *
         * No [CameraCharacteristics] key exposes a valid range for
         * `COLOR_CORRECTION_GAINS`, so the long-standing positive sanity
         * clamp (0.5..4.0) is retained rather than inventing device data.
         */
        fun kelvinToColorGains(kelvin: Int): ColorGains {
            val k = kelvin.coerceIn(2000, 10000).toFloat()
            val rGain: Float
            val bGain: Float
            if (k < 6500f) {
                val t = (6500f - k) / 4500f
                rGain = 1.0f
                bGain = 1.0f + 1.8f * t
            } else {
                val t = (k - 6500f) / 3500f
                rGain = 1.0f + 1.5f * t
                bGain = 1.0f
            }
            return ColorGains(rGain.coerceIn(0.5f, 4.0f), 1.0f, 1.0f, bGain.coerceIn(0.5f, 4.0f))
        }

        fun kelvinToRggb(kelvin: Int): RggbChannelVector = kelvinToColorGains(kelvin).toRggbVector()

        internal fun shouldSkipPreviewSurfaceRebuild(
            surface: Surface?,
            isHighSpeedSession: Boolean,
        ): Boolean = surface != null && isHighSpeedSession

        /**
         * Selects a valid 60 fps constrained high-speed range per Camera2 contract:
         * - When [attachPreview] is false (single encoder surface), ONLY fixed `[60, 60]` is valid.
         * - When [attachPreview] is true (matching preview + encoder surface), variable `[30, 60]`
         *   (or highest-lower `upper == 60`) is allowed if `[60, 60]` is absent.
         * - Never selects 120/240 fps slow-motion ranges for a 60 fps encoder; returns `null` so
         *   the caller falls back honestly to 30 fps.
         */
        fun selectHighSpeedRangeFromPairs(
            ranges: List<Pair<Int, Int>>,
            attachPreview: Boolean = false,
        ): Pair<Int, Int>? {
            if (ranges.isEmpty()) return null

            // 1. Exact fixed [60, 60] is valid with or without a preview surface.
            ranges.firstOrNull { it.first == 60 && it.second == 60 }?.let { return it }

            // 2. Variable [min, 60] (e.g. [30, 60]) is only valid when a matching preview surface is attached.
            if (attachPreview) {
                val upper60 = ranges.filter { it.second == 60 }
                if (upper60.isNotEmpty()) {
                    return upper60.firstOrNull { it.first == 30 }
                        ?: upper60.maxByOrNull { it.first }
                }
            }

            // Never feed 120/240 fps high-speed ranges into a 60 fps encoder.
            return null
        }

        fun selectFpsRangeFromPairs(ranges: List<Pair<Int, Int>>, targetFps: Int): Pair<Int, Int> {
            if (targetFps >= 60) {
                val matching60 = ranges.filter { it.second == 60 }
                if (matching60.isNotEmpty()) {
                    val preferred = matching60.firstOrNull { it.first == 60 }
                        ?: matching60.firstOrNull { it.first == 30 }
                        ?: matching60.first()
                    return preferred
                }
            }

            val matchingUpper = ranges.filter { it.second == targetFps }
            if (matchingUpper.isNotEmpty()) {
                // Prioritize fixed range [targetFps, targetFps] (e.g. [30, 30])
                val exact = matchingUpper.firstOrNull { it.first == targetFps }
                if (exact != null) {
                    return exact
                }
                // Fallback to closest variable range (highest lower bound)
                return matchingUpper.maxByOrNull { it.first } ?: matchingUpper.first()
            }

            val containing = ranges.filter { targetFps in it.first..it.second }
            if (containing.isNotEmpty()) {
                return containing.minByOrNull { it.second - it.first }!!
            }

            val highest = ranges.maxByOrNull { it.second }
            if (highest != null && highest.second < targetFps) {
                return highest
            }

            return targetFps to targetFps
        }

        fun resolveAntibandingModeFallback(requested: String): Int = when (requested.lowercase()) {
            "50hz", "50" -> CaptureRequest.CONTROL_AE_ANTIBANDING_MODE_50HZ
            "60hz", "60" -> CaptureRequest.CONTROL_AE_ANTIBANDING_MODE_60HZ
            "off" -> CaptureRequest.CONTROL_AE_ANTIBANDING_MODE_OFF
            else -> CaptureRequest.CONTROL_AE_ANTIBANDING_MODE_AUTO
        }

        fun needsAutoScan(mode: Int, highSpeed: Boolean, locked: Boolean, manual: Float?): Boolean =
            mode == CaptureRequest.CONTROL_AF_MODE_AUTO && !highSpeed && !locked && manual == null

        fun selectAfModeFromModes(modes: IntArray): Int = when {
            modes.contains(CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_PICTURE) -> CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_PICTURE
            modes.contains(CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_VIDEO) -> CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_VIDEO
            modes.contains(CaptureRequest.CONTROL_AF_MODE_AUTO) -> CaptureRequest.CONTROL_AF_MODE_AUTO
            else -> CaptureRequest.CONTROL_AF_MODE_OFF
        }

        fun resolveNoiseReductionModeFromModes(
            modes: IntArray,
            preferFast: Boolean = false,
        ): Int? = if (preferFast) {
            when {
                modes.contains(CaptureRequest.NOISE_REDUCTION_MODE_FAST) -> CaptureRequest.NOISE_REDUCTION_MODE_FAST
                modes.contains(CaptureRequest.NOISE_REDUCTION_MODE_OFF) -> CaptureRequest.NOISE_REDUCTION_MODE_OFF
                else -> null
            }
        } else {
            when {
                modes.contains(CaptureRequest.NOISE_REDUCTION_MODE_HIGH_QUALITY) -> CaptureRequest.NOISE_REDUCTION_MODE_HIGH_QUALITY
                modes.contains(CaptureRequest.NOISE_REDUCTION_MODE_FAST) -> CaptureRequest.NOISE_REDUCTION_MODE_FAST
                else -> null
            }
        }

        fun resolveEdgeModeFromModes(
            modes: IntArray,
            preferFast: Boolean = false,
        ): Int? = if (preferFast) {
            when {
                modes.contains(CaptureRequest.EDGE_MODE_FAST) -> CaptureRequest.EDGE_MODE_FAST
                modes.contains(CaptureRequest.EDGE_MODE_OFF) -> CaptureRequest.EDGE_MODE_OFF
                else -> null
            }
        } else {
            when {
                modes.contains(CaptureRequest.EDGE_MODE_HIGH_QUALITY) -> CaptureRequest.EDGE_MODE_HIGH_QUALITY
                modes.contains(CaptureRequest.EDGE_MODE_FAST) -> CaptureRequest.EDGE_MODE_FAST
                else -> null
            }
        }

        fun resolveHotPixelModeFromModes(
            modes: IntArray,
            preferFast: Boolean = false,
        ): Int? = if (preferFast) {
            when {
                modes.contains(CaptureRequest.HOT_PIXEL_MODE_FAST) -> CaptureRequest.HOT_PIXEL_MODE_FAST
                modes.contains(CaptureRequest.HOT_PIXEL_MODE_OFF) -> CaptureRequest.HOT_PIXEL_MODE_OFF
                else -> null
            }
        } else {
            when {
                modes.contains(CaptureRequest.HOT_PIXEL_MODE_HIGH_QUALITY) -> CaptureRequest.HOT_PIXEL_MODE_HIGH_QUALITY
                modes.contains(CaptureRequest.HOT_PIXEL_MODE_FAST) -> CaptureRequest.HOT_PIXEL_MODE_FAST
                else -> null
            }
        }

        fun resolveFaceDetectModeFromModes(modes: IntArray): Int? = when {
            modes.contains(CaptureRequest.STATISTICS_FACE_DETECT_MODE_FULL) -> CaptureRequest.STATISTICS_FACE_DETECT_MODE_FULL
            modes.contains(CaptureRequest.STATISTICS_FACE_DETECT_MODE_SIMPLE) -> CaptureRequest.STATISTICS_FACE_DETECT_MODE_SIMPLE
            else -> null
        }
    }
}
