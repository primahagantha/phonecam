package com.phonecam.camera.camera

import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Build
import android.os.Bundle
import android.util.Log
import android.view.Surface
import java.nio.ByteBuffer

/** One encoded H.264 access unit, still in Annex-B form. */
class EncodedFrame(
    var buffer: ByteBuffer,
    var offset: Int,
    var length: Int,
    var ptsUs: Long,
    var isKeyframe: Boolean,
    var isCodecConfig: Boolean,
)

/**
 * Hardware / resilient software H.264 encoder fed from a [Surface].
 *
 * The encoder renders into a Surface provided by Camera2, so frames never travel
 * through the app's heap as raw pixels — the encoder's own buffer queue is the
 * only place pixel data lives (PRD §12: never send raw frames).
 *
 * Output is Annex-B. On API 26+ MediaCodec emits Annex-B for the AVC encoder by
 * default. Because `KEY_PREPEND_HEADER_TO_SYNC_FRAMES` is not universally
 * supported across OEMs, the drain loop caches `BUFFER_FLAG_CODEC_CONFIG`
 * (SPS+PPS) and prepends it to any keyframe lacking an inline Annex-B SPS so
 * mid-stream decoder (re)attachment works without a separate config exchange.
 */
class H264Encoder(
    private val width: Int,
    private val height: Int,
    private val fps: Int,
    private val bitrate: Int,
    private val onFrame: (EncodedFrame) -> Unit,
    private val onError: (String) -> Unit,
) {

    private var codec: MediaCodec? = null
    private var inputSurface: Surface? = null
    private val bufferInfo = MediaCodec.BufferInfo()

    var configuredWidth: Int = width
        private set
    var configuredHeight: Int = height
        private set
    var configuredFps: Int = fps
        private set
    var configuredBitrate: Int = bitrate
        private set
    var configuredCodecName: String = "unknown"
        private set
    var isSubstituted: Boolean = false
        private set

    @Volatile
    private var running = false

    @Volatile
    private var drainThread: Thread? = null

    /** The Surface to hand to Camera2 as an output target. */
    val surface: Surface?
        get() = inputSurface

    val codecName: String?
        get() = runCatching { codec?.name }.getOrNull() ?: configuredCodecName

    internal data class EncodeCandidate(
        val width: Int,
        val height: Int,
        val fps: Int,
        val bitrate: Int,
        val codecName: String? = null,
    )

    fun start(): Surface? {
        if (running) return inputSurface

        Log.i(TAG, "requesting encoder: ${width}x${height} @ ${fps}fps, bitrate=$bitrate")

        val hardwareCodecs = queryHardwareAvcCodecs()
        val plan = buildEncodePlan(width, height, fps, bitrate, hardwareCodecs)
        for (cand in plan) {
            val isFallback = cand.width != width || cand.height != height || cand.fps != fps
            val surface = tryConfigureAndStart(cand, cand.codecName)
            if (surface != null) {
                configuredWidth = cand.width
                configuredHeight = cand.height
                configuredFps = cand.fps
                configuredBitrate = cand.bitrate
                isSubstituted = isFallback
                Log.i(
                    TAG,
                    "encoder successfully active: ${configuredWidth}x${configuredHeight}@${configuredFps} " +
                        "(${configuredCodecName}, substituted=$isSubstituted)"
                )
                return surface
            }
        }

        Log.e(TAG, "all encoder candidates failed")
        onError("Couldn't start video encoding on this phone.")
        return null
    }

    private fun createCodecInstance(specificCodecName: String?): MediaCodec? =
        if (specificCodecName != null) {
            runCatching { MediaCodec.createByCodecName(specificCodecName) }.getOrNull()
        } else {
            runCatching { MediaCodec.createEncoderByType(MIME) }.getOrNull()
        }

    private fun tryConfigureAndStart(
        cand: EncodeCandidate,
        specificCodecName: String?,
    ): Surface? {
        // Probe capabilities once on a temporary codec instance so format steps are tailored.
        val probe = createCodecInstance(specificCodecName) ?: return null
        val caps = runCatching { probe.codecInfo.getCapabilitiesForType(MIME) }.getOrNull()
        val isCbr = caps?.encoderCapabilities?.isBitrateModeSupported(
            MediaCodecInfo.EncoderCapabilities.BITRATE_MODE_CBR,
        ) ?: true
        val baselineLevels = caps?.profileLevels
            ?.filter { it.profile == MediaCodecInfo.CodecProfileLevel.AVCProfileBaseline }
            ?.map { it.level }
        val avcLevel = selectAvcLevelFor(
            width = cand.width,
            height = cand.height,
            fps = cand.fps,
            supportedBaselineLevels = baselineLevels,
        )

        val formatAttempts = listOf(
            // (a) CBR + profile/level + opRate + lowLatency
            configureMediaFormat(
                cand = cand,
                isCbr = isCbr,
                specificCodecName = specificCodecName,
                includeOperatingRate = true,
                avcLevel = avcLevel,
            ),
            // (b) CBR + no opRate
            configureMediaFormat(
                cand = cand,
                isCbr = isCbr,
                specificCodecName = specificCodecName,
                includeOperatingRate = false,
                avcLevel = avcLevel,
            ),
            // (c) VBR + no profile/level
            configureMediaFormat(
                cand = cand,
                isCbr = false,
                specificCodecName = specificCodecName,
                includeOperatingRate = false,
                avcLevel = null,
            ),
            // (d) minimal basic format without KEY_LATENCY, KEY_MAX_B_FRAMES, or KEY_CAPTURE_RATE
            createBasicMediaFormat(cand.width, cand.height, cand.fps, cand.bitrate),
        )

        var firstCodec: MediaCodec? = probe
        for ((idx, format) in formatAttempts.withIndex()) {
            val activeCodec = firstCodec ?: createCodecInstance(specificCodecName) ?: return null
            firstCodec = null
            var surface: Surface? = null
            try {
                activeCodec.configure(format, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
                surface = activeCodec.createInputSurface()
                activeCodec.start()
                codec = activeCodec
                inputSurface = surface
                configuredCodecName = activeCodec.name
                running = true
                startDrainLoop()
                return surface
            } catch (t: Throwable) {
                Log.w(
                    TAG,
                    "encoder attempt #${idx + 1} failed on ${activeCodec.name} (${cand.width}x${cand.height}@${cand.fps}): ${t.message}",
                )
                runCatching { activeCodec.stop() }
                runCatching { activeCodec.release() }
                runCatching { surface?.release() }
            }
        }
        return null
    }

    /** Live bitrate change without restarting the encoder (PRD §48). */
    fun updateBitrate(newBitrate: Int) {
        val target = codec ?: return
        runCatching {
            val params = Bundle().apply {
                putInt(MediaCodec.PARAMETER_KEY_VIDEO_BITRATE, newBitrate)
            }
            target.setParameters(params)
        }.onFailure { Log.w(TAG, "bitrate update rejected: ${it.javaClass.simpleName}") }
    }

    /** Forces a keyframe so a newly attached decoder can start immediately. */
    fun requestKeyframe() {
        val target = codec ?: return
        runCatching {
            target.setParameters(Bundle().apply { putInt(MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME, 0) })
        }
    }

    /** Requests an immediate sync frame (IDR keyframe). */
    fun requestSyncFrame() {
        requestKeyframe()
    }

    fun stop() {
        running = false
        runCatching { drainThread?.interrupt() }
        runCatching { drainThread?.join(DRAIN_JOIN_TIMEOUT_MS) }
        drainThread = null
        runCatching { codec?.stop() }
        runCatching { codec?.release() }
        runCatching { inputSurface?.release() }
        codec = null
        inputSurface = null
    }

    /**
     * Drains the encoder on its own thread.
     */
    private fun startDrainLoop() {
        drainThread = Thread({
            val target = codec ?: return@Thread
            var reusableFrame: EncodedFrame? = null
            var cachedConfig: ByteArray? = null
            while (running) {
                try {
                    val index = target.dequeueOutputBuffer(bufferInfo, DEQUEUE_TIMEOUT_US)
                    if (index == MediaCodec.INFO_TRY_AGAIN_LATER) continue
                    if (index == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                        continue
                    }
                    if (index < 0) continue

                    try {
                        val buffer = target.getOutputBuffer(index)
                        if (buffer != null && bufferInfo.size > 0) {
                            val isConfig = bufferInfo.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG != 0
                            val isKey = bufferInfo.flags and MediaCodec.BUFFER_FLAG_KEY_FRAME != 0

                            if (isConfig) {
                                val configBytes = ByteArray(bufferInfo.size)
                                val pos = buffer.position()
                                try {
                                    buffer.position(bufferInfo.offset)
                                    buffer.get(configBytes)
                                } finally {
                                    buffer.position(pos)
                                }
                                cachedConfig = configBytes
                            }

                            val outputBuf: ByteBuffer
                            val outputOffset: Int
                            val outputLength: Int
                            val cfg = cachedConfig
                            if (isKey && !isConfig && cfg != null && !hasAnnexBSps(buffer, bufferInfo.offset, bufferInfo.size)) {
                                val combined = ByteArray(cfg.size + bufferInfo.size)
                                System.arraycopy(cfg, 0, combined, 0, cfg.size)
                                val pos = buffer.position()
                                try {
                                    buffer.position(bufferInfo.offset)
                                    buffer.get(combined, cfg.size, bufferInfo.size)
                                } finally {
                                    buffer.position(pos)
                                }
                                outputBuf = ByteBuffer.wrap(combined)
                                outputOffset = 0
                                outputLength = combined.size
                            } else {
                                outputBuf = buffer
                                outputOffset = bufferInfo.offset
                                outputLength = bufferInfo.size
                            }

                            val frame = reusableFrame?.apply {
                                this.buffer = outputBuf
                                this.offset = outputOffset
                                this.length = outputLength
                                this.ptsUs = bufferInfo.presentationTimeUs
                                this.isKeyframe = isKey
                                this.isCodecConfig = isConfig
                            } ?: EncodedFrame(
                                buffer = outputBuf,
                                offset = outputOffset,
                                length = outputLength,
                                ptsUs = bufferInfo.presentationTimeUs,
                                isKeyframe = isKey,
                                isCodecConfig = isConfig,
                            ).also { reusableFrame = it }
                            onFrame(frame)
                        }
                    } finally {
                        target.releaseOutputBuffer(index, false)
                    }
                } catch (t: Throwable) {
                    if (!running) return@Thread
                    Log.e(TAG, "encoder drain failed", t)
                    onError("Video encoding stopped unexpectedly.")
                    running = false
                    return@Thread
                }
            }
        }, "phonecam-h264-encoder").apply {
            priority = Thread.NORM_PRIORITY + 2
            start()
        }
    }

    private fun configureMediaFormat(
        cand: EncodeCandidate,
        isCbr: Boolean = true,
        specificCodecName: String? = null,
        iFrameInterval: Int = I_FRAME_INTERVAL_SECONDS,
        includeOperatingRate: Boolean = true,
        avcLevel: Int? = null,
    ): MediaFormat = configureMediaFormat(
        width = cand.width,
        height = cand.height,
        fps = cand.fps,
        bitrate = cand.bitrate,
        isCbr = isCbr,
        specificCodecName = specificCodecName,
        iFrameInterval = iFrameInterval,
        includeOperatingRate = includeOperatingRate,
        avcLevel = avcLevel,
    )

    companion object {
        private const val TAG = "H264Encoder"
        private const val MIME = MediaFormat.MIMETYPE_VIDEO_AVC
        private const val I_FRAME_INTERVAL_SECONDS = 1
        internal const val DEQUEUE_TIMEOUT_US = 2_000L
        private const val DRAIN_JOIN_TIMEOUT_MS = 500L

        internal fun operatingRateFor(fps: Int): Int = (fps * 2).coerceAtLeast(60)

        internal fun queryHardwareAvcCodecs(): List<String> = runCatching {
            val list = MediaCodecList(MediaCodecList.REGULAR_CODECS)
            list.codecInfos
                .filter { info ->
                    val isHw = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                        runCatching { info.isHardwareAccelerated }.getOrDefault(false)
                    } else {
                        !info.name.startsWith("OMX.google.", ignoreCase = true) &&
                            !info.name.startsWith("c2.android.", ignoreCase = true)
                    }
                    info.isEncoder &&
                        info.supportedTypes.any { it.equals(MIME, ignoreCase = true) } &&
                        isHw
                }
                .map { it.name }
                .distinct()
        }.getOrDefault(emptyList())

        /**
         * Builds the ordered encoder fallback plan:
         * 1. Hardware: for each shape (`target@fps` -> `1280x720@fps` -> `target@30` -> `1280x720@30` -> `854x480@30` -> `640x480@30`),
         *    exhaust `null` (platform default) and ALL [hardwareCodecs] before shrinking resolution!
         * 2. Software (`c2.android.avc.encoder`, then `OMX.google.h264.encoder`) only after all HW attempts fail.
         */
        internal fun buildEncodePlan(
            width: Int,
            height: Int,
            fps: Int,
            bitrate: Int,
            hardwareCodecs: List<String> = emptyList(),
        ): List<EncodeCandidate> {
            val shapes = buildList {
                add(EncodeCandidate(width, height, fps, bitrate))
                if (width > 1280 || height > 720) {
                    val hdBitrate = if (fps >= 60) bitrate.coerceAtMost(8_000_000) else bitrate.coerceAtMost(4_000_000)
                    add(EncodeCandidate(1280, 720, fps, hdBitrate))
                }
                if (fps > 30) {
                    add(EncodeCandidate(width, height, 30, bitrate.coerceAtMost(VideoConfigResolver.recommendedBitrate(width, height, 30))))
                    if (width > 1280 || height > 720) {
                        add(EncodeCandidate(1280, 720, 30, bitrate.coerceAtMost(4_000_000)))
                    }
                }
                if (width > 854 || height > 480) {
                    add(EncodeCandidate(854, 480, fps.coerceAtMost(30), bitrate.coerceAtMost(2_000_000)))
                }
                if (width > 640 || height > 480) {
                    add(EncodeCandidate(640, 480, fps.coerceAtMost(30), bitrate.coerceAtMost(1_500_000)))
                }
            }.distinctBy { Triple(it.width, it.height, it.fps) }

            val hwPool = (listOf<String?>(null) + hardwareCodecs.filter {
                it != "c2.android.avc.encoder" && it != "OMX.google.h264.encoder"
            }).distinct()
            val swPool = listOf("c2.android.avc.encoder", "OMX.google.h264.encoder")
            return buildList {
                for (shape in shapes) {
                    for (codecName in hwPool) {
                        add(shape.copy(codecName = codecName))
                    }
                }
                for (codecName in swPool) {
                    for (shape in shapes) {
                        add(shape.copy(codecName = codecName))
                    }
                }
            }
        }

        private data class AvcLevelSpec(
            val level: Int,
            val maxMbPerFrame: Int,
            val maxMbPerSec: Long,
        )

        private val AVC_LEVEL_TABLE = listOf(
            AvcLevelSpec(MediaCodecInfo.CodecProfileLevel.AVCLevel3, 1_620, 40_500L),
            AvcLevelSpec(MediaCodecInfo.CodecProfileLevel.AVCLevel31, 3_600, 108_000L),
            AvcLevelSpec(MediaCodecInfo.CodecProfileLevel.AVCLevel32, 5_120, 216_000L),
            AvcLevelSpec(MediaCodecInfo.CodecProfileLevel.AVCLevel4, 8_192, 245_760L),
            AvcLevelSpec(MediaCodecInfo.CodecProfileLevel.AVCLevel41, 8_192, 245_760L),
            AvcLevelSpec(MediaCodecInfo.CodecProfileLevel.AVCLevel42, 8_704, 522_240L),
            AvcLevelSpec(MediaCodecInfo.CodecProfileLevel.AVCLevel5, 22_080, 589_824L),
            AvcLevelSpec(MediaCodecInfo.CodecProfileLevel.AVCLevel51, 36_864, 983_040L),
            AvcLevelSpec(MediaCodecInfo.CodecProfileLevel.AVCLevel52, 36_864, 2_073_600L),
        )

        /**
         * Returns the minimum AVC level required for `(width, height, fps)`, validated
         * against [supportedBaselineLevels] when provided by `MediaCodecInfo.CodecCapabilities`.
         * Returns `null` if the codec does not advertise Baseline at a sufficient level.
         */
        internal fun selectAvcLevelFor(
            width: Int,
            height: Int,
            fps: Int,
            supportedBaselineLevels: List<Int>? = null,
        ): Int? {
            val mbW = (width + 15) / 16
            val mbH = (height + 15) / 16
            val mbFrame = mbW * mbH
            val mbPerSec = mbFrame.toLong() * fps.coerceAtLeast(1)
            val requiredSpec = AVC_LEVEL_TABLE.firstOrNull {
                it.maxMbPerFrame >= mbFrame && it.maxMbPerSec >= mbPerSec
            } ?: AVC_LEVEL_TABLE.last()

            if (supportedBaselineLevels == null) {
                return requiredSpec.level
            }
            if (supportedBaselineLevels.isEmpty()) {
                return null
            }
            val requiredIndex = AVC_LEVEL_TABLE.indexOfFirst { it.level == requiredSpec.level }
            for (idx in requiredIndex until AVC_LEVEL_TABLE.size) {
                val candidate = AVC_LEVEL_TABLE[idx].level
                if (supportedBaselineLevels.contains(candidate)) {
                    return candidate
                }
            }
            return null
        }

        internal fun createBasicMediaFormat(
            width: Int,
            height: Int,
            fps: Int,
            bitrate: Int,
        ): MediaFormat {
            return MediaFormat.createVideoFormat(MIME, width, height).apply {
                setInteger(
                    MediaFormat.KEY_COLOR_FORMAT,
                    MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface,
                )
                setInteger(MediaFormat.KEY_BIT_RATE, bitrate)
                setInteger(MediaFormat.KEY_FRAME_RATE, fps)
                setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, I_FRAME_INTERVAL_SECONDS)
            }
        }

        internal fun configureMediaFormat(
            width: Int,
            height: Int,
            fps: Int,
            bitrate: Int,
            isCbr: Boolean = true,
            specificCodecName: String? = null,
            iFrameInterval: Int = I_FRAME_INTERVAL_SECONDS,
            includeOperatingRate: Boolean = true,
            avcLevel: Int? = selectAvcLevelFor(width, height, fps),
        ): MediaFormat {
            val format = MediaFormat.createVideoFormat(MIME, width, height).apply {
                setInteger(
                    MediaFormat.KEY_COLOR_FORMAT,
                    MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface,
                )
                setInteger(MediaFormat.KEY_BIT_RATE, bitrate)
                setInteger(MediaFormat.KEY_FRAME_RATE, fps)
                setInteger(MediaFormat.KEY_CAPTURE_RATE, fps)
                setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, iFrameInterval)

                // Constant Bitrate (CBR) or fallback to VBR if CBR unsupported
                val bitrateMode = if (isCbr) {
                    MediaCodecInfo.EncoderCapabilities.BITRATE_MODE_CBR
                } else {
                    MediaCodecInfo.EncoderCapabilities.BITRATE_MODE_VBR
                }
                setInteger(MediaFormat.KEY_BITRATE_MODE, bitrateMode)

                // Always pair KEY_PROFILE with an explicit KEY_LEVEL matching (width, height, fps)
                // so OEM DSPs never reject 1080p60/4K with an implicitly low default level.
                if (avcLevel != null) {
                    setInteger(
                        MediaFormat.KEY_PROFILE,
                        MediaCodecInfo.CodecProfileLevel.AVCProfileBaseline,
                    )
                    setInteger(MediaFormat.KEY_LEVEL, avcLevel)
                }

                // Keep hardware encoder DSP clocked up for real-time low latency (API 23+).
                if (includeOperatingRate && Build.VERSION.SDK_INT >= Build.VERSION_CODES.M) {
                    setInteger(MediaFormat.KEY_OPERATING_RATE, operatingRateFor(fps))
                }

                // Disallow B-frames to prevent reordering latency (API 29+)
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                    setInteger(MediaFormat.KEY_MAX_B_FRAMES, 0)
                }

                // In API 30+ (Build.VERSION_CODES.R), set KEY_LATENCY = 0 for real-time low latency
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                    setInteger(MediaFormat.KEY_LATENCY, 0)
                }

                setInteger(MediaFormat.KEY_PRIORITY, 0)
            }
            return format
        }

        internal fun hasAnnexBSps(bytes: ByteArray, offset: Int = 0, size: Int = bytes.size): Boolean {
            if (size < 4 || offset < 0 || offset + size > bytes.size) return false
            val end = offset + size
            var i = offset
            while (i + 3 < end) {
                if (bytes[i] == 0.toByte() && bytes[i + 1] == 0.toByte() && bytes[i + 2] == 1.toByte()) {
                    val nalType = bytes[i + 3].toInt() and 0x1F
                    if (nalType == 7) return true
                    i += 4
                } else {
                    i++
                }
            }
            return false
        }

        private fun hasAnnexBSps(buffer: ByteBuffer, offset: Int, size: Int): Boolean {
            if (size < 4) return false
            val end = offset + size
            var i = offset
            while (i + 3 < end) {
                if (buffer.get(i) == 0.toByte() &&
                    buffer.get(i + 1) == 0.toByte() &&
                    buffer.get(i + 2) == 1.toByte()
                ) {
                    val nalType = buffer.get(i + 3).toInt() and 0x1F
                    if (nalType == 7) return true
                    i += 4
                } else {
                    i++
                }
            }
            return false
        }
    }
}
