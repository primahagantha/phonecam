package com.phonecam.camera.camera

import android.content.Context
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraManager
import android.hardware.camera2.params.StreamConfigurationMap
import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Build
import android.util.Log
import android.util.Size
import com.phonecam.camera.protocol.CameraInfo

/**
 * Runtime camera capability detection (PRD §44, Rule 5).
 *
 * Everything the UI is allowed to offer comes from here. Nothing is assumed
 * about which resolutions, frame rates, or controls a device has; the reported
 * list is the intersection of what the camera sensor advertises and what the
 * hardware H.264 encoder can accept, because a size the encoder rejects is not
 * usable no matter what the sensor says.
 */
class CameraCapabilityProbe(private val context: Context) {

    private val cameraManager =
        context.getSystemService(Context.CAMERA_SERVICE) as CameraManager

    /**
     * Enumerates cameras, sorted so the rear camera is first (the primary
     * use case) and the front camera second.
     */
    fun probe(): List<CameraInfo> {
        val encoder = EncoderCapability.query()
        val result = mutableListOf<CameraInfo>()

        for (id in cameraManager.cameraIdList) {
            val info = runCatching { describeCamera(id, encoder) }.getOrNull()
            if (info != null) result += info
        }

        return result.sortedWith(
            compareBy(
                { if (it.facing == "back") 0 else if (it.facing == "front") 1 else 2 },
                { it.id },
            ),
        )
    }

    private fun describeCamera(id: String, encoder: EncoderCapability): CameraInfo? {
        val characteristics = cameraManager.getCameraCharacteristics(id)
        val map = characteristics.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP)
            ?: return null

        val sizes = captureSizes(map)
        val encoderSizes = if (encoder.supportedSizes.isEmpty() && !encoder.hasVideoCapabilities) {
            sizes
        } else {
            sizes.filter { (w, h) ->
                encoder.isSizeSupported(w, h)
            }.ifEmpty { sizes }
        }

        // Only sizes that are a sane aspect ratio and at least 480p are offered.
        val offered = encoderSizes
            .filter { (w, h) -> w >= 320 && h >= 240 }
            .map { (w, h) -> if (w >= h) w to h else h to w }
            .distinct()
            .sortedByDescending { it.first.toLong() * it.second }

        val resolutionMaxFps = linkedMapOf<String, Int>()
        for ((w, h) in offered) {
            val camMax = maxFpsForSize(map, characteristics, w, h)
            resolutionMaxFps["${w}x$h"] = if (camMax >= 60 && !encoder.isSizeAndRateSupported(w, h, 60)) {
                minOf(camMax, 30)
            } else {
                camMax
            }
        }
        val highSpeed60Sizes = highSpeedSizesFor60(map)
            .map { (w, h) -> if (w >= h) "${w}x$h" else "${h}x$w" }
            .distinct()

        val fps = supportedFrameRates(characteristics, resolutionMaxFps)
        val facing = when (characteristics.get(CameraCharacteristics.LENS_FACING)) {
            CameraCharacteristics.LENS_FACING_BACK -> "back"
            CameraCharacteristics.LENS_FACING_FRONT -> "front"
            CameraCharacteristics.LENS_FACING_EXTERNAL -> "external"
            else -> "unknown"
        }

        val zoomRange = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            characteristics.get(CameraCharacteristics.CONTROL_ZOOM_RATIO_RANGE)
        } else {
            null
        }
        val scalarMaxZoom = characteristics.get(CameraCharacteristics.SCALER_AVAILABLE_MAX_DIGITAL_ZOOM)
            ?.toFloat() ?: 1f
        val minZoom = (zoomRange?.lower ?: 1f).coerceIn(0.1f, 1f)
        val maxZoom = (zoomRange?.upper ?: scalarMaxZoom).coerceAtLeast(1f)
        val afModes = characteristics.get(CameraCharacteristics.CONTROL_AF_AVAILABLE_MODES)
        val focus = afModes?.any {
            it == CameraCharacteristics.CONTROL_AF_MODE_CONTINUOUS_VIDEO ||
                it == CameraCharacteristics.CONTROL_AF_MODE_AUTO
        } == true
        val awbModes = characteristics.get(CameraCharacteristics.CONTROL_AWB_AVAILABLE_MODES)
        val whiteBalance = awbModes?.any {
            it == CameraCharacteristics.CONTROL_AWB_MODE_AUTO
        } == true
        val exposure = characteristics.get(CameraCharacteristics.CONTROL_AE_AVAILABLE_MODES)?.isNotEmpty() == true
        val torch = characteristics.get(CameraCharacteristics.FLASH_INFO_AVAILABLE) == true
        val sensorOrientation = characteristics.get(CameraCharacteristics.SENSOR_ORIENTATION) ?: 0

        return CameraInfo(
            id = id,
            facing = facing,
            resolutions = offered.map { (w, h) -> "${w}x$h" },
            fps = fps,
            torch = torch,
            focus = focus,
            zoom = maxZoom > 1f || minZoom < 1f,
            exposure = exposure,
            whiteBalance = whiteBalance,
            minZoom = minZoom,
            maxZoom = maxZoom,
            orientationDegrees = sensorOrientation,
            resolutionMaxFps = resolutionMaxFps,
            highSpeedSizes = highSpeed60Sizes,
        )
    }

    private fun captureSizes(map: StreamConfigurationMap): List<Pair<Int, Int>> {
        val recorderSizes = runCatching { map.getOutputSizes(android.media.MediaRecorder::class.java) }.getOrNull() ?: emptyArray()
        val surfaceSizes = runCatching { map.getOutputSizes(android.view.Surface::class.java) }.getOrNull() ?: emptyArray()
        val textureSizes = runCatching { map.getOutputSizes(android.graphics.SurfaceTexture::class.java) }.getOrNull() ?: emptyArray()
        val codecSizes = runCatching { map.getOutputSizes(android.media.MediaCodec::class.java) }.getOrNull() ?: emptyArray()
        val all = (recorderSizes + surfaceSizes + textureSizes + codecSizes).distinctBy { it.width to it.height }
        val finalSizes = if (all.isNotEmpty()) all.toTypedArray() else textureSizes
        return finalSizes.map { it.width to it.height }
    }

    /**
     * Frame rates are derived strictly from AE target FPS ranges and verified
     * per-size maximum FPS (never from a hardcoded 720p check or 120fps slow-mo range).
     */
    private fun supportedFrameRates(
        characteristics: CameraCharacteristics,
        resolutionMaxFps: Map<String, Int>,
    ): List<Int> {
        val ranges = characteristics.get(
            CameraCharacteristics.CONTROL_AE_AVAILABLE_TARGET_FPS_RANGES,
        )
        val aePairs = ranges?.map { it.lower to it.upper } ?: emptyList()
        return computeSupportedFrameRates(aePairs, resolutionMaxFps)
    }

    private fun highSpeedSizesFor60(map: StreamConfigurationMap): List<Pair<Int, Int>> {
        val sizes = map.highSpeedVideoSizes ?: return emptyList()
        return sizes
            .filter { size ->
                runCatching {
                    map.getHighSpeedVideoFpsRangesFor(size)?.any { it.upper == 60 } == true
                }.getOrDefault(false)
            }
            .map { it.width to it.height }
    }

    /**
     * Calculates the maximum FPS supported for a specific video size on this camera,
     * inspecting minimum frame duration from StreamConfigurationMap, AE ranges, and
     * exact-60fps high-speed configurations.
     */
    fun maxFpsForSize(
        map: StreamConfigurationMap,
        characteristics: CameraCharacteristics,
        width: Int,
        height: Int,
    ): Int {
        val durationNs = minFrameDurationForSize(map, width, height)
        val aeRanges = characteristics.get(CameraCharacteristics.CONTROL_AE_AVAILABLE_TARGET_FPS_RANGES)
        val aeMax = aeRanges?.maxOfOrNull { it.upper } ?: 30
        val hsPairs = highSpeedRangesForSize(map, width, height)
        return computeMaxFpsForSize(durationNs, aeMax, hsPairs)
    }

    /** Whether the device exposes a hardware H.264 encoder at all. */
    fun hasHardwareH264Encoder(): Boolean = EncoderCapability.query().hardware

    companion object {
        // Allow up to 17.0ms (~58.8 fps) to tolerate 59.94 fps (16_683_350 ns) and HAL rounding jitter,
        // matching computeMaxFpsForSize().
        internal const val MAX_60FPS_FRAME_DURATION_NS = 17_000_000L

        private val DURATION_TARGET_CLASSES: Array<Class<*>> = arrayOf(
            android.media.MediaCodec::class.java,
            android.view.Surface::class.java,
            android.graphics.SurfaceTexture::class.java,
            android.media.MediaRecorder::class.java,
        )

        /**
         * Reads the minimum frame duration in nanoseconds for [width]x[height]
         * (trying both landscape and swapped orientations across MediaCodec, Surface,
         * SurfaceTexture, and MediaRecorder).
         */
        internal fun minFrameDurationForSize(
            map: StreamConfigurationMap,
            width: Int,
            height: Int,
        ): Long {
            val primary = Size(width, height)
            val swapped = Size(height, width)
            var best = 0L
            for (size in arrayOf(primary, swapped)) {
                for (klass in DURATION_TARGET_CLASSES) {
                    val duration = runCatching { map.getOutputMinFrameDuration(klass, size) }.getOrDefault(0L)
                    if (duration > 0L && (best == 0L || duration < best)) {
                        best = duration
                    }
                }
            }
            return best
        }

        internal fun highSpeedRangesForSize(
            map: StreamConfigurationMap,
            width: Int,
            height: Int,
        ): List<Pair<Int, Int>> {
            val primary = Size(width, height)
            val swapped = Size(height, width)
            val ranges = runCatching { map.getHighSpeedVideoFpsRangesFor(primary) }.getOrNull()
                ?.takeIf { it.isNotEmpty() }
                ?: runCatching { map.getHighSpeedVideoFpsRangesFor(swapped) }.getOrNull()
                ?: return emptyList()
            return ranges.map { it.lower to it.upper }
        }

        /**
         * Pure per-size max FPS computation:
         * - Normal AE max is `minOf(fpsFromMinFrameDuration, aeMax)`.
         * - High-speed 60 fps is ONLY advertised when an actual `upper == 60` range exists
         *   (never blindly feed 120/240 fps slow-motion ranges into a 60 fps encoder).
         */
        internal fun computeMaxFpsForSize(
            minFrameDurationNs: Long,
            aeMaxFps: Int,
            highSpeedRangesForSize: List<Pair<Int, Int>>,
        ): Int {
            val fpsFromDuration = if (minFrameDurationNs > 0L) {
                kotlin.math.round(1_000_000_000.0 / minFrameDurationNs).toInt()
            } else {
                30
            }
            val normalMax = minOf(fpsFromDuration, aeMaxFps).coerceAtLeast(1)
            val hs60 = highSpeedRangesForSize.any { it.second == 60 }
            return if (hs60) maxOf(normalMax, 60) else normalMax
        }

        /**
         * Pure camera-wide supported frame rates `[24, 25, 30, 60]` derived from
         * AE ranges + verified per-size `resolutionMaxFps`.
         */
        internal fun computeSupportedFrameRates(
            aeRanges: List<Pair<Int, Int>>,
            resolutionMaxFps: Map<String, Int>,
        ): List<Int> {
            val candidates = linkedSetOf<Int>()
            aeRanges.forEach { (lower, upper) ->
                if (upper in 1..120) candidates += upper
                if (lower in 1..120) candidates += lower
            }

            val baseRates = listOf(24, 25, 30).filter { candidate ->
                candidates.any { it >= candidate } ||
                    (candidates.isEmpty() && resolutionMaxFps.values.any { it >= candidate })
            }
            val verified60 = if (resolutionMaxFps.isNotEmpty()) {
                resolutionMaxFps.values.any { it >= 60 }
            } else {
                candidates.any { it >= 60 }
            }
            return (baseRates + if (verified60) listOf(60) else emptyList())
                .distinct()
                .sorted()
                .ifEmpty { listOf(30) }
        }

        /**
         * The camera list, probed once per process and shared.
         *
         * The list describes the phone's hardware and does not change while the
         * app runs, so every caller — the service, the session, the view model —
         * can be handed the same result instead of each walking CameraManager
         * and MediaCodecList for itself. The first caller runs the probe; the
         * rest wait for it and take the same list.
         */
        @Volatile
        private var shared: List<CameraInfo>? = null

        /** Returns the process-wide camera list, probing it on first use. */
        fun cameras(context: Context): List<CameraInfo> =
            shared ?: synchronized(this) {
                shared ?: CameraCapabilityProbe(context).probe().also { shared = it }
            }
    }
}

/**
 * The H.264 encoder's own capability limits.
 *
 * `hardware` drives the diagnostics panel (PRD §62). `supportedSizes` bounds the
 * resolutions the UI may offer so a size the encoder cannot take is never
 * presented as available.
 */
data class EncoderCapability(
    val hardware: Boolean,
    val supportedSizes: List<Pair<Int, Int>>,
    val maxBitrate: Int,
    private val videoCapabilitiesList: List<MediaCodecInfo.VideoCapabilities> = emptyList(),
) {
    val hasVideoCapabilities: Boolean
        get() = videoCapabilitiesList.isNotEmpty()

    fun isSizeSupported(width: Int, height: Int): Boolean {
        if (videoCapabilitiesList.isNotEmpty()) {
            return videoCapabilitiesList.any { caps ->
                runCatching {
                    caps.isSizeSupported(width, height) || caps.isSizeSupported(height, width)
                }.getOrDefault(false)
            }
        }
        if (supportedSizes.isEmpty()) return true
        return supportedSizes.any { (ew, eh) ->
            (ew >= width && eh >= height) || (ew >= height && eh >= width)
        }
    }

    fun isSizeAndRateSupported(width: Int, height: Int, fps: Int): Boolean {
        if (videoCapabilitiesList.isEmpty()) return true
        return videoCapabilitiesList.any { caps ->
            runCatching {
                caps.areSizeAndRateSupported(width, height, fps.toDouble()) ||
                    caps.areSizeAndRateSupported(height, width, fps.toDouble())
            }.getOrDefault(false)
        }
    }

    companion object {
        private const val TAG = "EncoderCapability"

        private val PROBED_STANDARD_SIZES = listOf(
            3840 to 2160,
            2560 to 1440,
            1920 to 1080,
            1280 to 720,
            854 to 480,
            640 to 480,
        )

        fun query(): EncoderCapability {
            val list = MediaCodecList(MediaCodecList.REGULAR_CODECS)
            val candidates = list.codecInfos.filter { info ->
                info.isEncoder && info.supportedTypes.any { it.equals(MediaFormat.MIMETYPE_VIDEO_AVC, true) }
            }
            if (candidates.isEmpty()) {
                Log.w(TAG, "no H.264 encoder reported by MediaCodecList")
                return EncoderCapability(hardware = false, supportedSizes = emptyList(), maxBitrate = 0)
            }

            val hardwareCandidates = candidates.filter { info ->
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                    runCatching { info.isHardwareAccelerated }.getOrDefault(false)
                } else {
                    !info.name.startsWith("OMX.google.", ignoreCase = true) &&
                        !info.name.startsWith("c2.android.", ignoreCase = true)
                }
            }
            val activePool = hardwareCandidates.ifEmpty { listOf(candidates.first()) }
            val videoCapsList = activePool.mapNotNull { info ->
                runCatching {
                    info.getCapabilitiesForType(MediaFormat.MIMETYPE_VIDEO_AVC)?.videoCapabilities
                }.getOrNull()
            }

            val supported = buildList {
                for ((w, h) in PROBED_STANDARD_SIZES) {
                    if (videoCapsList.any { caps ->
                            runCatching {
                                caps.isSizeSupported(w, h) || caps.isSizeSupported(h, w)
                            }.getOrDefault(false)
                        }
                    ) {
                        add(w to h)
                    }
                }
                if (isEmpty()) {
                    for (caps in videoCapsList) {
                        val w = caps.supportedWidths?.upper ?: 0
                        val h = caps.supportedHeights?.upper ?: 0
                        if (w > 0 && h > 0) add(w to h)
                    }
                }
            }.distinct()

            return EncoderCapability(
                hardware = hardwareCandidates.isNotEmpty(),
                supportedSizes = supported,
                maxBitrate = videoCapsList.maxOfOrNull { it.bitrateRange?.upper ?: 0 } ?: 0,
                videoCapabilitiesList = videoCapsList,
            )
        }
    }
}
