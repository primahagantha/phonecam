package com.phonecam.camera.camera

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * Capability-based resolution selection (PRD §13, Rule 5, Rule 6).
 *
 * This is the logic that decides what the product does when a phone cannot do
 * what was asked. It is a pure function precisely so it can be tested without a
 * device: the fallback behaviour is the part most likely to regress, and the part
 * PRD Rule 6 is most explicit about.
 */
class VideoConfigResolverTest {

    /** A typical mid-range phone: 1080p and 720p, but no 60 fps. */
    private val midRangeSizes = listOf(1920 to 1080, 1280 to 720, 640 to 480)
    private val midRangeFps = listOf(24, 30)

    /** A low-end phone that tops out at 720p. */
    private val lowEndSizes = listOf(1280 to 720, 640 to 480)
    private val lowEndFps = listOf(30)

    @Test
    fun `honours a supported request without substitution`() {
        val resolved = VideoConfigResolver.resolve(
            requestedResolution = "1280x720",
            requestedFps = 30,
            requestedBitrate = null,
            supportedSizes = midRangeSizes,
            supportedFps = midRangeFps,
        )

        assertEquals(1280, resolved.width)
        assertEquals(720, resolved.height)
        assertEquals(30, resolved.fps)
        assertFalse(resolved.substituted)
        assertNull(resolved.notice)
    }

    @Test
    fun `substitutes an unsupported resolution and explains why`() {
        val resolved = VideoConfigResolver.resolve(
            requestedResolution = "1920x1080",
            requestedFps = 30,
            requestedBitrate = null,
            supportedSizes = lowEndSizes,
            supportedFps = lowEndFps,
        )

        // PRD §38 wants the user told what happened, in the product's voice.
        assertEquals(1280, resolved.width)
        assertEquals(720, resolved.height)
        assertTrue(resolved.substituted)
        assertEquals("1080p isn't supported by this camera. Using 720p instead.", resolved.notice)
    }

    @Test
    fun `substitutes an unsupported frame rate without downgrading resolution`() {
        val resolved = VideoConfigResolver.resolve(
            requestedResolution = "1920x1080",
            requestedFps = 60,
            requestedBitrate = null,
            supportedSizes = midRangeSizes,
            supportedFps = midRangeFps,
        )

        // Resolution is honoured; only the frame rate gives way.
        assertEquals(1920, resolved.width)
        assertEquals(30, resolved.fps)
        assertTrue(resolved.substituted)
        assertEquals("60fps isn't supported by this camera. Using 30 fps instead.", resolved.notice)
    }

    @Test
    fun `never silently raises the frame rate above the request`() {
        // Asking for 24 fps on a 60 fps capable phone must stay at 24, not jump
        // to 60, which would triple the bitrate without being asked.
        val resolved = VideoConfigResolver.resolve(
            requestedResolution = "1280x720",
            requestedFps = 24,
            requestedBitrate = null,
            supportedSizes = listOf(1920 to 1080, 1280 to 720),
            supportedFps = listOf(24, 30, 60),
        )
        assertEquals(24, resolved.fps)
    }

    @Test
    fun `picks the largest supported size for an auto request`() {
        val resolved = VideoConfigResolver.resolve(
            requestedResolution = "auto",
            requestedFps = null,
            requestedBitrate = null,
            supportedSizes = midRangeSizes,
            supportedFps = midRangeFps,
        )
        assertEquals(1920, resolved.width)
        assertEquals(1080, resolved.height)
    }

    @Test
    fun `caps an auto frame rate at 30 for stability`() {
        // PRD §47 prefers a stable 30 over a less stable 60 when the user has not
        // asked for anything specific.
        val resolved = VideoConfigResolver.resolve(
            requestedResolution = "auto",
            requestedFps = null,
            requestedBitrate = null,
            supportedSizes = midRangeSizes,
            supportedFps = listOf(24, 30, 60),
        )
        assertEquals(30, resolved.fps)
    }

    @Test
    fun `degrades gracefully when the camera reports no capabilities`() {
        // A camera that failed to report must not crash the stream; the product
        // starts at the most conservative preset and can be corrected later.
        val resolved = VideoConfigResolver.resolve(
            requestedResolution = "1920x1080",
            requestedFps = 30,
            requestedBitrate = null,
            supportedSizes = emptyList(),
            supportedFps = emptyList(),
        )
        assertEquals(VideoPreset.LOW.width, resolved.width)
        assertEquals(VideoPreset.LOW.height, resolved.height)
        assertTrue(resolved.substituted)
        assertNotNull(resolved.notice)
    }

    @Test
    fun `honours an explicit bitrate over the preset default`() {
        val resolved = VideoConfigResolver.resolve(
            requestedResolution = "1280x720",
            requestedFps = 30,
            requestedBitrate = 2_500_000,
            supportedSizes = midRangeSizes,
            supportedFps = midRangeFps,
        )
        assertEquals(2_500_000, resolved.bitrate)
    }

    @Test
    fun `derives a bitrate from the chosen preset when none is requested`() {
        val resolved = VideoConfigResolver.resolve(
            requestedResolution = "1920x1080",
            requestedFps = 30,
            requestedBitrate = null,
            supportedSizes = midRangeSizes,
            supportedFps = midRangeFps,
        )
        assertEquals(VideoPreset.HIGH.targetBitrate, resolved.bitrate)
    }

    @Test
    fun `normalises a portrait request to landscape`() {
        // The encoder always emits sensor-native landscape, so a portrait ask
        // resolves to the matching landscape size.
        val resolved = VideoConfigResolver.resolve(
            requestedResolution = "1080x1920",
            requestedFps = 30,
            requestedBitrate = null,
            supportedSizes = midRangeSizes,
            supportedFps = midRangeFps,
        )
        assertEquals(1920, resolved.width)
        assertEquals(1080, resolved.height)
    }

    @Test
    fun `parses resolution strings and rejects malformed ones`() {
        assertEquals(1280 to 720, VideoPreset.parseResolution("1280x720"))
        assertNull(VideoPreset.parseResolution("720p"))
        assertNull(VideoPreset.parseResolution(""))
        assertNull(VideoPreset.parseResolution("1280x"))
        assertNull(VideoPreset.parseResolution("axb"))
    }

    @Test
    fun `nearestFps prefers a supported rate at or below the request`() {
        assertEquals(30, VideoConfigResolver.nearestFps(30, listOf(24, 30, 60)))
        assertEquals(24, VideoConfigResolver.nearestFps(25, listOf(24, 30, 60)))
        assertEquals(30, VideoConfigResolver.nearestFps(45, listOf(24, 30, 60)))
        // Below every supported rate, the lowest supported rate is the only
        // honest answer rather than inventing an unsupported one.
        assertEquals(24, VideoConfigResolver.nearestFps(10, listOf(24, 30)))
    }

    @Test
    fun `prefers 1080p60 when normal AE supports 60fps even if highSpeedSizes is 720p`() {
        val resolved = VideoConfigResolver.resolve(
            requestedResolution = "1920x1080",
            requestedFps = 60,
            requestedBitrate = null,
            supportedSizes = midRangeSizes,
            supportedFps = listOf(24, 30, 60),
            highSpeedSizes = listOf(1280 to 720),
            supportsNormalAe60 = true,
        )

        assertEquals(1920, resolved.width)
        assertEquals(1080, resolved.height)
        assertEquals(60, resolved.fps)
        assertFalse(resolved.substituted)
    }

    @Test
    fun `snaps 60fps to highSpeedSizes only when normal AE 60fps is unavailable`() {
        val resolved = VideoConfigResolver.resolve(
            requestedResolution = "1920x1080",
            requestedFps = 60,
            requestedBitrate = null,
            supportedSizes = midRangeSizes,
            supportedFps = listOf(24, 30, 60),
            highSpeedSizes = listOf(1280 to 720),
            supportsNormalAe60 = false,
        )

        assertEquals(1280, resolved.width)
        assertEquals(720, resolved.height)
        assertEquals(60, resolved.fps)
        assertTrue(resolved.substituted)
    }

    @Test
    fun `picks largest highSpeedSizes resolution at or below requested 1080p60`() {
        // Snapdragon 680 / Redmi Note 11 style capabilities: normal AE tops at 30fps,
        // high-speed configs expose 1280x720, 720x480, 640x480.
        val resolved = VideoConfigResolver.resolve(
            requestedResolution = "1920x1080",
            requestedFps = 60,
            requestedBitrate = null,
            supportedSizes = listOf(1920 to 1080, 1280 to 720, 720 to 480, 640 to 480),
            supportedFps = listOf(24, 30),
            highSpeedSizes = listOf(640 to 480, 1280 to 720, 720 to 480),
            supportsNormalAe60 = false,
        )

        assertEquals(1280, resolved.width)
        assertEquals(720, resolved.height)
        assertEquals(60, resolved.fps)
        assertTrue(resolved.substituted)
    }

    @Test
    fun `respects per-size resolutionMaxFps and caps 4K at 30fps with clear notice`() {
        val sizes = listOf(3840 to 2160, 1920 to 1080, 1280 to 720)
        val perSize = mapOf(
            "3840x2160" to 30,
            "1920x1080" to 60,
            "1280x720" to 60,
        )
        val resolved4k60 = VideoConfigResolver.resolve(
            requestedResolution = "3840x2160",
            requestedFps = 60,
            requestedBitrate = null,
            supportedSizes = sizes,
            supportedFps = listOf(24, 30, 60),
            supportsNormalAe60 = true,
            resolutionMaxFps = perSize,
        )
        assertEquals(3840, resolved4k60.width)
        assertEquals(2160, resolved4k60.height)
        assertEquals(30, resolved4k60.fps)
        assertTrue(resolved4k60.substituted)
        assertEquals(ResolvedVideoConfig.FPS_MODE_FALLBACK, resolved4k60.fpsMode)
        assertNotNull(resolved4k60.notice)
        assertTrue(resolved4k60.notice!!.contains("1080p"))

        val resolved1080p60 = VideoConfigResolver.resolve(
            requestedResolution = "1920x1080",
            requestedFps = 60,
            requestedBitrate = null,
            supportedSizes = sizes,
            supportedFps = listOf(24, 30, 60),
            supportsNormalAe60 = true,
            resolutionMaxFps = perSize,
        )
        assertEquals(1920, resolved1080p60.width)
        assertEquals(1080, resolved1080p60.height)
        assertEquals(60, resolved1080p60.fps)
        assertFalse(resolved1080p60.substituted)
        assertEquals(ResolvedVideoConfig.FPS_MODE_NORMAL_AE, resolved1080p60.fpsMode)
        assertNull(resolved1080p60.notice)
    }

    @Test
    fun `distinguishes highSpeedSizes 720p60 from 1080p30 when resolutionMaxFps is supplied`() {
        val sizes = listOf(1920 to 1080, 1280 to 720, 640 to 480)
        val perSize = mapOf(
            "1920x1080" to 30,
            "1280x720" to 60,
            "640x480" to 30,
        )
        val resolved720p60 = VideoConfigResolver.resolve(
            requestedResolution = "1280x720",
            requestedFps = 60,
            requestedBitrate = null,
            supportedSizes = sizes,
            supportedFps = listOf(24, 30, 60),
            highSpeedSizes = listOf(1280 to 720),
            supportsNormalAe60 = false,
            resolutionMaxFps = perSize,
        )
        assertEquals(1280, resolved720p60.width)
        assertEquals(720, resolved720p60.height)
        assertEquals(60, resolved720p60.fps)
        assertFalse(resolved720p60.substituted)
        assertEquals(ResolvedVideoConfig.FPS_MODE_HIGH_SPEED, resolved720p60.fpsMode)

        // Explicit Auto resolution + 60 fps picks the largest 60 fps size (720p60).
        val resolvedAuto60 = VideoConfigResolver.resolve(
            requestedResolution = "auto",
            requestedFps = 60,
            requestedBitrate = null,
            supportedSizes = sizes,
            supportedFps = listOf(24, 30, 60),
            highSpeedSizes = listOf(1280 to 720),
            supportsNormalAe60 = false,
            resolutionMaxFps = perSize,
        )
        assertEquals(1280, resolvedAuto60.width)
        assertEquals(720, resolvedAuto60.height)
        assertEquals(60, resolvedAuto60.fps)
        assertEquals(ResolvedVideoConfig.FPS_MODE_HIGH_SPEED, resolvedAuto60.fpsMode)
    }

    @Test
    fun `uses per-size normalAe60Sizes so small normal-ae 60fps size never misclassifies 720p high-speed`() {
        val resolved = VideoConfigResolver.resolve(
            requestedResolution = "1280x720",
            requestedFps = 60,
            requestedBitrate = null,
            supportedSizes = listOf(1920 to 1080, 1280 to 720, 640 to 480),
            supportedFps = listOf(24, 30, 60),
            highSpeedSizes = listOf(1280 to 720),
            supportsNormalAe60 = true,
            resolutionMaxFps = mapOf("1920x1080" to 30, "1280x720" to 60, "640x480" to 60),
            normalAe60Sizes = listOf(640 to 480),
        )
        assertEquals(1280, resolved.width)
        assertEquals(720, resolved.height)
        assertEquals(60, resolved.fps)
        assertEquals(ResolvedVideoConfig.FPS_MODE_HIGH_SPEED, resolved.fpsMode)
    }
}
