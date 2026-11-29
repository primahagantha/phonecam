package com.phonecam.camera.camera

/**
 * The quality ladder from PRD §14.
 *
 * These are product targets, not guarantees: [nearestSupported] resolves a
 * requested preset to what the device can actually do, and the UI surfaces the
 * substitution rather than failing (PRD §13, §38, Rule 6).
 */
enum class VideoPreset(
    val width: Int,
    val height: Int,
    val fps: Int,
    val targetBitrate: Int,
) {
    LOW(640, 480, 30, 1_500_000),
    BALANCED(1280, 720, 30, 4_000_000),
    HIGH(1920, 1080, 30, 8_000_000),

    /**
     * 60 fps is only reachable through a Camera2 *high speed* session, and every
     * device that has one offers it at 720p (the sensor reads out fewer pixels to
     * hit the rate). Asking for 1080p60 is asking for a session the camera does
     * not have, so the preset names the size the rate actually comes with.
     */
    HIGH_FPS(1280, 720, 60, 12_000_000),
    ;

    val label: String
        get() = when (this) {
            LOW -> "480p30"
            BALANCED -> "720p30"
            HIGH -> "1080p30"
            HIGH_FPS -> "720p60"
        }

    val resolution: String
        get() = "${width}x$height"

    /** Ladder order used by adaptive quality (PRD §48): worst first. */
    val ladderRank: Int
        get() = ordinal

    companion object {
        /** Ordered from best to worst, which is the order adaptive quality steps down. */
        val descending: List<VideoPreset> = listOf(HIGH_FPS, HIGH, BALANCED, LOW)

        fun fromResolution(width: Int, height: Int, fps: Int): VideoPreset? =
            entries.firstOrNull { it.width == width && it.height == height && it.fps == fps }

        /** Parses `"1280x720"`; returns `null` when malformed. */
        fun parseResolution(value: String): Pair<Int, Int>? {
            val match = Regex("^(\\d{2,5})x(\\d{2,5})$").find(value.trim()) ?: return null
            val width = match.groupValues[1].toIntOrNull() ?: return null
            val height = match.groupValues[2].toIntOrNull() ?: return null
            return width to height
        }
    }
}

/** A concrete capture configuration the device has been proven to support. */
data class ResolvedVideoConfig(
    val width: Int,
    val height: Int,
    val fps: Int,
    val bitrate: Int,
    /** True when the requested configuration had to be substituted. */
    val substituted: Boolean,
    /** The user-facing explanation, or `null` when the request was honoured. */
    val notice: String?,
    /** Capture FPS mode: `"normal_ae"`, `"high_speed"`, or `"fallback"`. */
    val fpsMode: String = FPS_MODE_NORMAL_AE,
) {
    companion object {
        const val FPS_MODE_NORMAL_AE = "normal_ae"
        const val FPS_MODE_HIGH_SPEED = "high_speed"
        const val FPS_MODE_FALLBACK = "fallback"
    }
}

/**
 * Capability-aware selection.
 *
 * Inputs are the sizes and frame rates reported by the camera and the H.264
 * encoder for a given camera id. Nothing is assumed about the device: PRD Rule 5
 * forbids presuming that every Android phone does 1080p60.
 */
object VideoConfigResolver {

    /**
     * Resolves [requestedResolution] / [requestedFps] / [requestedBitrate] to a
     * supported configuration, consulting per-size [resolutionMaxFps] and
     * [highSpeedSizes] cleanly and generating a clear fallback notice when a
     * requested `(resolution, fps)` pair isn't supported together.
     */
    fun resolve(
        requestedResolution: String?,
        requestedFps: Int?,
        requestedBitrate: Int?,
        supportedSizes: List<Pair<Int, Int>>,
        supportedFps: List<Int>,
        /**
         * Sizes the camera can do at 60 fps in a constrained high-speed session.
         */
        highSpeedSizes: List<Pair<Int, Int>> = emptyList(),
        /**
         * True when normal AE ranges support 60 fps (e.g. `[60, 60]` or `[30, 60]`),
         * allowing normal-session 60 fps on sizes whose minFrameDuration supports 60 fps.
         */
        supportsNormalAe60: Boolean = false,
        /**
         * Verified per-size max FPS map (`"WxH" -> maxFps`) from [CameraCapabilityProbe].
         * When populated, resolution + FPS compatibility is checked per size so e.g.
         * 4K@30 lenses never silently misreport 4K@60.
         */
        resolutionMaxFps: Map<String, Int> = emptyMap(),
        /**
         * Optional per-size list of dimensions supporting normal-AE 60 fps. When provided,
         * high-speed vs normal-AE session selection is resolved accurately per chosen size
         * instead of using a camera-wide boolean.
         */
        normalAe60Sizes: List<Pair<Int, Int>>? = null,
    ): ResolvedVideoConfig {
        if (supportedSizes.isEmpty()) {
            // No capability data yet: fall back to the most conservative preset
            // so the stream can start and be corrected once caps arrive.
            return ResolvedVideoConfig(
                width = VideoPreset.LOW.width,
                height = VideoPreset.LOW.height,
                fps = supportedFps.minOrNull() ?: 30,
                bitrate = VideoPreset.LOW.targetBitrate,
                substituted = true,
                notice = "This camera didn't report its supported sizes. Using 480p.",
                fpsMode = ResolvedVideoConfig.FPS_MODE_FALLBACK,
            )
        }

        val normalizedHighSpeed = highSpeedSizes
            .map { (w, h) -> maxOf(w, h) to minOf(w, h) }
            .distinct()
        val normalizedNormalAe60 = normalAe60Sizes
            ?.map { (w, h) -> maxOf(w, h) to minOf(w, h) }
            ?.distinct()
        val anyNormalAe60 = normalizedNormalAe60?.isNotEmpty() ?: supportsNormalAe60
        val target = requestedResolution?.let { VideoPreset.parseResolution(it) }
            ?.let { (w, h) -> maxOf(w, h) to minOf(w, h) }
        val requested = requestedFps?.takeIf { it > 0 }

        val effectiveSupportedFps = if (!anyNormalAe60 && normalizedHighSpeed.isNotEmpty()) {
            (supportedFps + 60).distinct().sorted()
        } else {
            supportedFps.distinct().sorted()
        }

        // Per-size resolutionMaxFps path: honour explicit resolution vs explicit FPS
        // honestly with clear notices when a resolution + FPS pair isn't supported together.
        if (resolutionMaxFps.isNotEmpty()) {
            val normalizedMaxFps = resolutionMaxFps.entries.associate { (k, v) ->
                val parsed = VideoPreset.parseResolution(k)
                val key = if (parsed != null) "${maxOf(parsed.first, parsed.second)}x${minOf(parsed.first, parsed.second)}" else k
                key to v
            }

            val chosenSize = when {
                target != null -> nearestSize(target.first, target.second, supportedSizes)
                requested != null && requested >= 60 -> {
                    val sizesSupporting60 = supportedSizes
                        .map { (w, h) -> maxOf(w, h) to minOf(w, h) }
                        .distinct()
                        .filter { (w, h) -> (normalizedMaxFps["${w}x$h"] ?: 0) >= 60 }
                    if (sizesSupporting60.isNotEmpty()) largest(sizesSupporting60) else largest(supportedSizes)
                }
                else -> largest(supportedSizes)
            }

            val sizeKey = "${chosenSize.first}x${chosenSize.second}"
            val sizeSupportsNormalAe60 = normalizedNormalAe60?.contains(chosenSize) ?: supportsNormalAe60
            val sizeMaxFps = normalizedMaxFps[sizeKey]
                ?: if (normalizedHighSpeed.contains(chosenSize) || sizeSupportsNormalAe60) 60 else 30
            val allowedFpsForSize = effectiveSupportedFps.filter { it <= sizeMaxFps }.ifEmpty {
                listOf(sizeMaxFps.coerceAtMost(30))
            }

            val chosenFps = when (requested) {
                null -> allowedFpsForSize.maxOrNull()?.coerceAtMost(30) ?: 30
                else -> nearestFps(requested, allowedFpsForSize)
            }

            val resolutionSubstituted = target != null && target != chosenSize
            val fpsSubstituted = requested != null && requested != chosenFps
            val requiresHighSpeed = chosenFps >= 60 && !sizeSupportsNormalAe60 && normalizedHighSpeed.contains(chosenSize)
            val fpsMode = when {
                fpsSubstituted -> ResolvedVideoConfig.FPS_MODE_FALLBACK
                requiresHighSpeed -> ResolvedVideoConfig.FPS_MODE_HIGH_SPEED
                else -> ResolvedVideoConfig.FPS_MODE_NORMAL_AE
            }

            val best60Size = normalizedMaxFps.entries
                .filter { it.value >= 60 }
                .mapNotNull { VideoPreset.parseResolution(it.key) }
                .maxByOrNull { it.first.toLong() * it.second }

            val notice = when {
                resolutionSubstituted && fpsSubstituted ->
                    "${label(target!!.first, target.second)}@${requested} fps isn't supported by this camera. " +
                        "Using ${label(chosenSize.first, chosenSize.second)} at $chosenFps fps instead."
                resolutionSubstituted ->
                    "${label(target!!.first, target.second)} isn't supported by this camera. " +
                        "Using ${label(chosenSize.first, chosenSize.second)} instead."
                fpsSubstituted && requested >= 60 && best60Size != null ->
                    "${label(chosenSize.first, chosenSize.second)}@${requested} fps isn't supported on this lens " +
                        "(max $sizeMaxFps fps at ${label(chosenSize.first, chosenSize.second)}, " +
                        "60 fps up to ${label(best60Size.first, best60Size.second)}). " +
                        "Using ${label(chosenSize.first, chosenSize.second)} at $chosenFps fps."
                fpsSubstituted ->
                    "${requested}fps isn't supported at ${label(chosenSize.first, chosenSize.second)} on this lens. " +
                        "Using $chosenFps fps instead."
                else -> null
            }

            val bitrate = requestedBitrate ?: recommendedBitrate(chosenSize.first, chosenSize.second, chosenFps)
            return ResolvedVideoConfig(
                width = chosenSize.first,
                height = chosenSize.second,
                fps = chosenFps,
                bitrate = bitrate,
                substituted = resolutionSubstituted || fpsSubstituted,
                notice = notice,
                fpsMode = fpsMode,
            )
        }

        val chosenSize = when {
            target == null -> largest(supportedSizes)
            else -> nearestSize(target.first, target.second, supportedSizes)
        }

        val chosenFps = when {
            requested == null -> effectiveSupportedFps.maxOrNull()?.coerceAtMost(30) ?: 30
            effectiveSupportedFps.isEmpty() -> requested
            else -> nearestFps(requested, effectiveSupportedFps)
        }

        // Legacy fallback path when per-size resolutionMaxFps was not provided:
        // Only constrain to high-speed sizes when normal AE 60 fps is not available for the chosen size.
        val chosenSupportsNormalAe60 = normalizedNormalAe60?.contains(chosenSize) ?: supportsNormalAe60
        val finalSize = if (chosenFps >= 60 && !chosenSupportsNormalAe60 && normalizedHighSpeed.isNotEmpty()) {
            largestHighSpeedAtOrBelow(chosenSize.first, chosenSize.second, normalizedHighSpeed)
        } else {
            chosenSize
        }

        val bitrate = requestedBitrate ?: recommendedBitrate(finalSize.first, finalSize.second, chosenFps)

        val resolutionSubstituted = target != null && target != finalSize
        val fpsSubstituted = requested != null && requested != chosenFps
        val finalSupportsNormalAe60 = normalizedNormalAe60?.contains(finalSize) ?: supportsNormalAe60
        val requiresHighSpeed = chosenFps >= 60 && !finalSupportsNormalAe60 && normalizedHighSpeed.contains(finalSize)
        val fpsMode = when {
            fpsSubstituted -> ResolvedVideoConfig.FPS_MODE_FALLBACK
            requiresHighSpeed -> ResolvedVideoConfig.FPS_MODE_HIGH_SPEED
            else -> ResolvedVideoConfig.FPS_MODE_NORMAL_AE
        }

        val notice = when {
            resolutionSubstituted && fpsSubstituted ->
                "${label(target!!.first, target.second)}${requested}fps isn't supported by this camera. " +
                    "Using ${label(finalSize.first, finalSize.second)}$chosenFps instead."
            resolutionSubstituted ->
                "${label(target!!.first, target.second)} isn't supported by this camera. " +
                    "Using ${label(finalSize.first, finalSize.second)} instead."
            fpsSubstituted ->
                "${requested}fps isn't supported by this camera. Using $chosenFps fps instead."
            else -> null
        }

        return ResolvedVideoConfig(
            width = finalSize.first,
            height = finalSize.second,
            fps = chosenFps,
            bitrate = bitrate,
            substituted = resolutionSubstituted || fpsSubstituted,
            notice = notice,
            fpsMode = fpsMode,
        )
    }

    /** Recommended target bitrate for a resolution & frame rate. */
    fun recommendedBitrate(width: Int, height: Int, fps: Int): Int {
        val w = maxOf(width, height)
        val h = minOf(width, height)
        val highFps = fps >= 60
        return when {
            h >= 2160 -> if (highFps) 20_000_000 else 16_000_000
            h >= 1440 -> if (highFps) 16_000_000 else 12_000_000
            h >= 1080 -> if (highFps) 12_000_000 else 8_000_000
            h >= 720 -> if (highFps) 6_000_000 else 4_000_000
            else -> if (highFps) 2_500_000 else 1_500_000
        }
    }

    /** The largest supported size, preferring landscape orientation, capped at 1080p for streaming. */
    private fun largest(sizes: List<Pair<Int, Int>>): Pair<Int, Int> {
        val landscape = sizes.map { (w, h) -> if (w >= h) w to h else h to w }
        val capped = landscape.filter { (w, h) -> w <= 1920 && h <= 1080 }
        val pool = if (capped.isNotEmpty()) capped else landscape
        return pool.maxByOrNull { it.first.toLong() * it.second } ?: pool.first()
    }

    /**
     * Picks the largest high-speed video resolution at or below [width] x [height]
     * (landscape-normalised), falling back to [nearestSize] only if every
     * high-speed size exceeds the request.
     */
    internal fun largestHighSpeedAtOrBelow(
        width: Int,
        height: Int,
        highSpeedSizes: List<Pair<Int, Int>>,
    ): Pair<Int, Int> {
        val targetW = maxOf(width, height)
        val targetH = minOf(width, height)
        val landscape = highSpeedSizes.map { (w, h) -> if (w >= h) w to h else h to w }.distinct()
        landscape.firstOrNull { it.first == targetW && it.second == targetH }?.let { return it }

        val targetAspect = targetW.toDouble() / targetH
        val fitting = landscape.filter { (w, h) -> w <= targetW && h <= targetH }
        if (fitting.isNotEmpty()) {
            return fitting.maxWith(
                compareBy<Pair<Int, Int>> { it.first.toLong() * it.second }
                    .thenByDescending { -kotlin.math.abs(it.first.toDouble() / it.second - targetAspect) },
            )
        }
        return nearestSize(targetW, targetH, landscape)
    }

    /**
     * Picks the supported size closest to [width] x [height], comparing by area
     * with a preference for exact matches and for landscape orientation so the
     * virtual camera output stays consistent (PRD §49).
     */
    fun nearestSize(width: Int, height: Int, sizes: List<Pair<Int, Int>>): Pair<Int, Int> {
        val landscape = sizes.map { (w, h) -> if (w >= h) w to h else h to w }
        landscape.firstOrNull { it.first == width && it.second == height }?.let { return it }

        val targetArea = width.toLong() * height
        val targetAspect = width.toDouble() / height
        return landscape.minByOrNull { (w, h) ->
            val area = w.toLong() * h
            val areaPenalty = if (area > targetArea) (area - targetArea) * 3 else targetArea - area
            val aspectPenalty = (kotlin.math.abs(w.toDouble() / h - targetAspect) * targetArea).toLong()
            areaPenalty + aspectPenalty
        } ?: landscape.first()
    }

    /**
     * Chooses the supported frame rate nearest to [requested], preferring one at
     * or below the request so a 30 fps ask never silently becomes 60 fps.
     */
    fun nearestFps(requested: Int, supported: List<Int>): Int {
        val sorted = supported.distinct().sorted()
        sorted.firstOrNull { it == requested }?.let { return it }
        return sorted.lastOrNull { it <= requested }
            ?: sorted.firstOrNull()
            ?: requested
    }

    private fun bitrateFor(width: Int, height: Int, fps: Int): Int {
        val perPixel = 0.09
        val raw = (width.toLong() * height * fps * perPixel).toLong()
        return raw.coerceIn(800_000L, 20_000_000L).toInt()
    }

    private fun label(width: Int, height: Int): String = "${minOf(width, height)}p"
}
