package com.phonecam.camera.camera

import android.media.MediaCodec
import android.media.MediaCodecInfo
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
 * default, and `KEY_PREPEND_HEADER_TO_SYNC_FRAMES` makes every keyframe carry
 * SPS+PPS, which is what makes mid-stream decoder (re)attachment work without a
 * separate configuration exchange.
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

        val plan = buildEncodePlan(width, height, fps, bitrate)
        for (cand in plan) {
            val isFallback = cand.width != width || cand.height != height || cand.fps != fps
            val surface = tryConfigureAndStart(cand, cand.codecName, isFallback)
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

    private fun tryConfigureAndStart(
        cand: EncodeCandidate,
        specificCodecName: String?,
        isFallback: Boolean,
    ): Surface? {
        var created: MediaCodec? = null
        var surface: Surface? = null

        return try {
            created = if (specificCodecName != null) {
                runCatching { MediaCodec.createByCodecName(specificCodecName) }.getOrNull() ?: return null
            } else {
                runCatching { MediaCodec.createEncoderByType(MIME) }.getOrNull() ?: return null
            }

            val caps = runCatching { created.codecInfo.getCapabilitiesForType(MIME) }.getOrNull()
            val isCbr = caps?.encoderCapabilities?.isBitrateModeSupported(
                MediaCodecInfo.EncoderCapabilities.BITRATE_MODE_CBR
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

            val format = configureMediaFormat(
                cand = cand,
                isCbr = isCbr,
                specificCodecName = specificCodecName,
                includeOperatingRate = true,
                avcLevel = avcLevel,
            )

            var configured = false
            try {
                created.configure(format, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
                configured = true
            } catch (e: Throwable) {
                Log.w(TAG, "configure failed on ${created.name} (${cand.width}x${cand.height}@${cand.fps}, operatingRate): ${e.message}")
                runCatching { created.release() }
                created = null
            }

            if (!configured) {
                // Retry low-latency format without KEY_OPERATING_RATE in case the OEM DSP rejects it.
                created = if (specificCodecName != null) {
                    runCatching { MediaCodec.createByCodecName(specificCodecName) }.getOrNull() ?: return null
                } else {
                    runCatching { MediaCodec.createEncoderByType(MIME) }.getOrNull() ?: return null
                }

                val noOpRateFormat = configureMediaFormat(
                    cand = cand,
                    isCbr = isCbr,
                    specificCodecName = specificCodecName,
                    includeOperatingRate = false,
                    avcLevel = avcLevel,
                )
                try {
                    created.configure(noOpRateFormat, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
                    configured = true
                } catch (e: Throwable) {
                    Log.w(TAG, "configure without operating rate failed on ${created.name}: ${e.message}")
                    runCatching { created.release() }
                    created = null
                }
            }

            if (!configured) {
                // Clean basic fallback: omit KEY_PROFILE/KEY_LEVEL so OEM DSP picks a valid profile/level.
                created = if (specificCodecName != null) {
                    runCatching { MediaCodec.createByCodecName(specificCodecName) }.getOrNull() ?: return null
                } else {
                    runCatching { MediaCodec.createEncoderByType(MIME) }.getOrNull() ?: return null
                }

                val basicFormat = createBasicMediaFormat(cand.width, cand.height, cand.fps, cand.bitrate)
                try {
                    created.configure(basicFormat, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
                    configured = true
                } catch (e: Throwable) {
                    Log.w(TAG, "basic configure failed on ${created.name}: ${e.message}")
                    runCatching { created.release() }
                    return null
                }
            }

            val primary = created ?: return null
            var activeCodec: MediaCodec = primary
            var surface: Surface? = null
            var started = false

            try {
                surface = primary.createInputSurface()
                primary.start()
                started = true
            } catch (startErr: Throwable) {
                Log.w(TAG, "initial start failed on ${primary.name} (${cand.width}x${cand.height}): ${startErr.message}")
                runCatching { primary.stop() }
                runCatching { primary.release() }
                runCatching { surface?.release() }
                surface = null
            }

            if (!started) {
                // Secondary fallback: re-create clean codec with simplest baseline format
                val fallback = if (specificCodecName != null) {
                    runCatching { MediaCodec.createByCodecName(specificCodecName) }.getOrNull()
                } else {
                    runCatching { MediaCodec.createEncoderByType(MIME) }.getOrNull()
                } ?: return null

                val basicFormat = createBasicMediaFormat(cand.width, cand.height, cand.fps, cand.bitrate)
                fallback.configure(basicFormat, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
                val fallbackSurface = fallback.createInputSurface()
                fallback.start()
                activeCodec = fallback
                surface = fallbackSurface
            }

            val validSurface = surface ?: return null

            codec = activeCodec
            inputSurface = validSurface
            configuredCodecName = activeCodec.name
            running = true
            startDrainLoop()
            validSurface
        } catch (t: Throwable) {
            Log.w(TAG, "encoder candidate failed (${cand.width}x${cand.height}, codec=$specificCodecName): ${t.message}")
            runCatching { created?.stop() }
            runCatching { created?.release() }
            runCatching { surface?.release() }
            null
        }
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
                                this.isKeyframe = isKey || isConfig
                                this.isCodecConfig = isConfig
                            } ?: EncodedFrame(
                                buffer = outputBuf,
                                offset = outputOffset,
                                length = outputLength,
                                ptsUs = bufferInfo.presentationTimeUs,
                                isKeyframe = isKey || isConfig,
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

        /**
         * Builds the ordered encoder fallback plan:
         * 1. Hardware (`codecName = null`):
         *    `target@fps` -> `1280x720@fps` (preserving 60 fps!) -> `target@30` -> `1280x720@30` -> `854x480@30` -> `640x480@30`.
         * 2. Software (`c2.android.avc.encoder`, then `OMX.google.h264.encoder`) only after all HW attempts fail.
         */
        internal fun buildEncodePlan(
            width: Int,
            height: Int,
            fps: Int,
            bitrate: Int,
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

            val codecs = listOf<String?>(null, "c2.android.avc.encoder", "OMX.google.h264.encoder")
            return buildList {
                for (codecName in codecs) {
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
                setInteger(MediaFormat.KEY_CAPTURE_RATE, fps)
                setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 1)
                // Omit KEY_PROFILE and KEY_LEVEL on basic fallback so OEM DSPs pick a valid level.
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                    setInteger(MediaFormat.KEY_MAX_B_FRAMES, 0)
                }
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                    setInteger(MediaFormat.KEY_LATENCY, 0)
                }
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

        private fun hasAnnexBSps(buffer: ByteBuffer, offset: Int, size: Int): Boolean {
            if (size < 5) return false
            val pos = buffer.position()
            return try {
                buffer.position(offset)
                val b0 = buffer.get()
                val b1 = buffer.get()
                val b2 = buffer.get()
                if (b0 == 0.toByte() && b1 == 0.toByte() && b2 == 0.toByte() && size >= 5) {
                    val b3 = buffer.get()
                    val b4 = buffer.get()
                    b3 == 1.toByte() && (b4.toInt() and 0x1F) == 7
                } else if (b0 == 0.toByte() && b1 == 0.toByte() && b2 == 1.toByte()) {
                    val b3 = buffer.get()
                    (b3.toInt() and 0x1F) == 7
                } else {
                    false
                }
            } finally {
                buffer.position(pos)
            }
        }
    }
}
