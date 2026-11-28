package com.phonecam.camera.ui

import com.phonecam.camera.ui.components.PreviewScaleMode
import com.phonecam.camera.ui.components.calculatePreviewTransform
import com.phonecam.camera.ui.components.parseStreamDimensions
import com.phonecam.camera.ui.components.previewTransform
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * Verifies preview transformations and aspect ratio calculations across
 * portrait and landscape display modes (0°, 90°, 180°, 270°) and sensor orientations.
 *
 * Ensures letterbox/pillarbox black borders and stretching distortion are eliminated
 * when rotating the phone or switching between rear and front cameras.
 */
class CameraPreviewTransformTest {

    private val delta = 0.0001f

    // =========================================================================
    // 1. previewTransform Invocation & Edge Cases
    // =========================================================================

    @Test
    fun `previewTransform returns valid non-null Matrix for normal dimensions`() {
        val matrix = previewTransform(
            sensorOrientation = 90,
            displayRotationDegrees = 0,
            mirror = false,
            viewWidth = 1080,
            viewHeight = 1920,
        )
        assertNotNull(matrix)
    }

    @Test
    fun `previewTransform handles zero and negative dimensions gracefully`() {
        val zeroWidth = previewTransform(90, 0, false, 0, 1920)
        assertNotNull(zeroWidth)

        val zeroHeight = previewTransform(90, 0, false, 1080, 0)
        assertNotNull(zeroHeight)

        val negativeSize = previewTransform(90, 0, false, -1080, -1920)
        assertNotNull(negativeSize)
    }

    @Test
    fun `previewTransform 4-argument overload defaults displayRotationDegrees to 0`() {
        val matrix4 = previewTransform(
            sensorOrientation = 90,
            mirror = false,
            viewWidth = 1080,
            viewHeight = 1920,
        )
        assertNotNull(matrix4)

        // Camera2 SurfaceTexture BufferQueue already applies sensorOrientation into ROTATION_0,
        // so displayRotation=0 requires netRotation=0 and identity scale when buffer matches view.
        val calc0 = calculatePreviewTransform(
            sensorOrientation = 90,
            displayRotationDegrees = 0,
            mirror = false,
            viewWidth = 1080,
            viewHeight = 1920,
        )
        assertEquals(0, calc0.netRotation)
        assertEquals(1.0f, calc0.scaleX, delta)
        assertEquals(1.0f, calc0.scaleY, delta)
    }

    // =========================================================================
    // 2. Rear Camera (sensorOrientation = 90°, mirror = false)
    //    Camera2 TextureView contract: rotate solely by -displayRotationDegrees!
    // =========================================================================

    @Test
    fun `rear camera in portrait mode 0 deg needs zero extra rotation`() {
        val viewWidth = 1080
        val viewHeight = 2400

        val calc = calculatePreviewTransform(
            sensorOrientation = 90,
            displayRotationDegrees = 0,
            mirror = false,
            viewWidth = viewWidth,
            viewHeight = viewHeight,
        )

        assertEquals(0, calc.netRotation)
        assertFalse(calc.mirror)
        assertEquals(540f, calc.centerX, delta)
        assertEquals(1200f, calc.centerY, delta)
        assertEquals(1.0f, calc.scaleX, delta)
        assertEquals(1.0f, calc.scaleY, delta)
    }

    @Test
    fun `rear camera in landscape mode 90 deg rotates 270 deg with aspect compensation`() {
        val viewWidth = 1280
        val viewHeight = 720

        val calc = calculatePreviewTransform(
            sensorOrientation = 90,
            displayRotationDegrees = 90,
            mirror = false,
            viewWidth = viewWidth,
            viewHeight = viewHeight,
            bufferWidth = 1280,
            bufferHeight = 720,
            scaleMode = PreviewScaleMode.FitCenter,
        )

        // Net rotation: (-90 + 360) % 360 = 270° (never double-counts sensorOrientation!)
        assertEquals(270, calc.netRotation)
        assertFalse(calc.mirror)

        // Natural portrait BufferQueue frame (720x1280) rotated 270° fills 1280x720 1:1 edge-to-edge.
        assertEquals(720f / 1280f, calc.scaleX, delta)
        assertEquals(1280f / 720f, calc.scaleY, delta)
    }

    @Test
    fun `rear camera in reverse portrait mode 180 deg rotates 180 deg`() {
        val viewWidth = 1080
        val viewHeight = 2400

        val calc = calculatePreviewTransform(
            sensorOrientation = 90,
            displayRotationDegrees = 180,
            mirror = false,
            viewWidth = viewWidth,
            viewHeight = viewHeight,
        )

        assertEquals(180, calc.netRotation)
        assertFalse(calc.mirror)
        assertEquals(1.0f, calc.scaleX, delta)
        assertEquals(1.0f, calc.scaleY, delta)
    }

    @Test
    fun `rear camera in reverse landscape mode 270 deg rotates 90 deg with 1_1 scale`() {
        val viewWidth = 1280
        val viewHeight = 720

        val calc = calculatePreviewTransform(
            sensorOrientation = 90,
            displayRotationDegrees = 270,
            mirror = false,
            viewWidth = viewWidth,
            viewHeight = viewHeight,
            bufferWidth = 1280,
            bufferHeight = 720,
            scaleMode = PreviewScaleMode.FitCenter,
        )

        // Net rotation: (-270 + 360) % 360 = 90°
        assertEquals(90, calc.netRotation)
        assertFalse(calc.mirror)
        assertEquals(720f / 1280f, calc.scaleX, delta)
        assertEquals(1280f / 720f, calc.scaleY, delta)
    }

    // =========================================================================
    // 3. Front Camera (sensorOrientation = 270°, mirror = true)
    // =========================================================================

    @Test
    fun `front camera rotates solely by negative display rotation across all orientations`() {
        val calc0 = calculatePreviewTransform(270, 0, true, 1080, 1920, 1280, 720, PreviewScaleMode.FitCenter)
        assertEquals(0, calc0.netRotation)
        assertTrue(calc0.mirror)
        assertEquals(1.0f, calc0.scaleX, delta)
        assertEquals(1.0f, calc0.scaleY, delta)

        val calc90 = calculatePreviewTransform(270, 90, true, 1280, 720, 1280, 720, PreviewScaleMode.FitCenter)
        assertEquals(270, calc90.netRotation)
        assertTrue(calc90.mirror)
        assertEquals(720f / 1280f, calc90.scaleX, delta)
        assertEquals(1280f / 720f, calc90.scaleY, delta)

        val calc180 = calculatePreviewTransform(270, 180, true, 1080, 1920, 1280, 720, PreviewScaleMode.FitCenter)
        assertEquals(180, calc180.netRotation)
        assertTrue(calc180.mirror)

        val calc270 = calculatePreviewTransform(270, 270, true, 1280, 720, 1280, 720, PreviewScaleMode.FitCenter)
        assertEquals(90, calc270.netRotation)
        assertTrue(calc270.mirror)
        assertEquals(720f / 1280f, calc270.scaleX, delta)
        assertEquals(1280f / 720f, calc270.scaleY, delta)
    }

    // =========================================================================
    // 4. Tablet / Native Landscape Sensor (sensorOrientation = 0°, mirror = false)
    // =========================================================================

    @Test
    fun `tablet landscape sensor calculates correct net rotation across all angles`() {
        val w = 1920
        val h = 1080

        val rot0 = calculatePreviewTransform(0, 0, false, w, h, w, h, PreviewScaleMode.FitCenter)
        assertEquals(0, rot0.netRotation)
        assertEquals(1.0f, rot0.scaleX, delta)
        assertEquals(1.0f, rot0.scaleY, delta)

        val rot90 = calculatePreviewTransform(0, 90, false, h, w, w, h, PreviewScaleMode.FitCenter)
        assertEquals(270, rot90.netRotation)
        assertEquals(w.toFloat() / h.toFloat(), rot90.scaleX, delta)
        assertEquals(h.toFloat() / w.toFloat(), rot90.scaleY, delta)

        val rot180 = calculatePreviewTransform(0, 180, false, w, h, w, h, PreviewScaleMode.FitCenter)
        assertEquals(180, rot180.netRotation)
        assertEquals(1.0f, rot180.scaleX, delta)

        val rot270 = calculatePreviewTransform(0, 270, false, h, w, w, h, PreviewScaleMode.FitCenter)
        assertEquals(90, rot270.netRotation)
        assertEquals(w.toFloat() / h.toFloat(), rot270.scaleX, delta)
        assertEquals(h.toFloat() / w.toFloat(), rot270.scaleY, delta)
    }

    // =========================================================================
    // 5. aspectRatioOf Across Portrait and Landscape
    // =========================================================================

    @Test
    fun `aspectRatioOf returns 9_16 in portrait and 16_9 in landscape for 1080p`() {
        val res = "1920x1080"
        val sensorRear = 90

        // Display rotation 0° -> Portrait (9:16)
        val portraitRatio = aspectRatioOf(res, sensorOrientation = sensorRear, displayRotation = 0)
        assertEquals(1080f / 1920f, portraitRatio, delta)
        assertEquals(9f / 16f, portraitRatio, delta)

        // Display rotation 90° -> Landscape (16:9)
        val landscapeRatio = aspectRatioOf(res, sensorOrientation = sensorRear, displayRotation = 90)
        assertEquals(1920f / 1080f, landscapeRatio, delta)
        assertEquals(16f / 9f, landscapeRatio, delta)

        // Display rotation 180° -> Reverse Portrait (9:16)
        val revPortraitRatio = aspectRatioOf(res, sensorOrientation = sensorRear, displayRotation = 180)
        assertEquals(9f / 16f, revPortraitRatio, delta)

        // Display rotation 270° -> Reverse Landscape (16:9)
        val revLandscapeRatio = aspectRatioOf(res, sensorOrientation = sensorRear, displayRotation = 270)
        assertEquals(16f / 9f, revLandscapeRatio, delta)
    }

    @Test
    fun `aspectRatioOf preserves 4_3 aspect ratio for 640x480`() {
        val res = "640x480"
        val sensorRear = 90

        // Portrait: 480 / 640 = 3:4 (0.75)
        val portrait = aspectRatioOf(res, sensorOrientation = sensorRear, displayRotation = 0)
        assertEquals(480f / 640f, portrait, delta)
        assertEquals(0.75f, portrait, delta)

        // Landscape: 640 / 480 = 4:3 (1.3333f)
        val landscape = aspectRatioOf(res, sensorOrientation = sensorRear, displayRotation = 90)
        assertEquals(640f / 480f, landscape, delta)
    }

    @Test
    fun `aspectRatioOf handles 4K 3840x2160 correctly`() {
        val res = "3840x2160"
        val sensorRear = 90

        val portrait = aspectRatioOf(res, sensorOrientation = sensorRear, displayRotation = 0)
        assertEquals(2160f / 3840f, portrait, delta)
        assertEquals(9f / 16f, portrait, delta)

        val landscape = aspectRatioOf(res, sensorOrientation = sensorRear, displayRotation = 90)
        assertEquals(3840f / 2160f, landscape, delta)
        assertEquals(16f / 9f, landscape, delta)
    }

    @Test
    fun `aspectRatioOf normalizes inverted resolution strings`() {
        // Even if reported as "1080x1920" (height x width swapped)
        val invertedRes = "1080x1920"
        val sensorRear = 90

        val portrait = aspectRatioOf(invertedRes, sensorOrientation = sensorRear, displayRotation = 0)
        assertEquals(9f / 16f, portrait, delta)

        val landscape = aspectRatioOf(invertedRes, sensorOrientation = sensorRear, displayRotation = 90)
        assertEquals(16f / 9f, landscape, delta)
    }

    @Test
    fun `aspectRatioOf handles null and invalid resolution gracefully`() {
        val sensorRear = 90

        // null resolution
        assertEquals(9f / 16f, aspectRatioOf(null, sensorRear, 0), delta)
        assertEquals(16f / 9f, aspectRatioOf(null, sensorRear, 90), delta)

        // empty string
        assertEquals(9f / 16f, aspectRatioOf("", sensorRear, 0), delta)
        assertEquals(16f / 9f, aspectRatioOf("", sensorRear, 90), delta)

        // invalid string
        assertEquals(9f / 16f, aspectRatioOf("invalid", sensorRear, 0), delta)
        assertEquals(16f / 9f, aspectRatioOf("abc x def", sensorRear, 90), delta)

        // zero or negative values
        assertEquals(9f / 16f, aspectRatioOf("0x0", sensorRear, 0), delta)
        assertEquals(16f / 9f, aspectRatioOf("-1920x1080", sensorRear, 90), delta)
    }

    // =========================================================================
    // 6. Zero Aspect Distortion for Mismatched View vs Buffer (e.g. 440x180 vs 1280x720)
    // =========================================================================

    @Test
    fun `mismatched 440x180 view with 1280x720 buffer has zero distortion across all rotations`() {
        val viewWidth = 440
        val viewHeight = 180
        val bufferWidth = 1280
        val bufferHeight = 720
        val rotations = listOf(0, 90, 180, 270)
        val sensors = listOf(
            Triple(90, false, "rear"),
            Triple(270, true, "front"),
            Triple(0, false, "tablet"),
        )

        for ((sensorOrientation, mirror, _) in sensors) {
            for (displayRotation in rotations) {
                for (mode in PreviewScaleMode.entries) {
                    val calc = calculatePreviewTransform(
                        sensorOrientation = sensorOrientation,
                        displayRotationDegrees = displayRotation,
                        mirror = mirror,
                        viewWidth = viewWidth,
                        viewHeight = viewHeight,
                        bufferWidth = bufferWidth,
                        bufferHeight = bufferHeight,
                        scaleMode = mode,
                    )

                    // BufferQueue delivers [naturalW x naturalH] into TextureView before Matrix.
                    val sensorSwaps = (sensorOrientation % 180) != 0
                    val naturalW = if (sensorSwaps) minOf(bufferWidth, bufferHeight) else maxOf(bufferWidth, bufferHeight)
                    val naturalH = if (sensorSwaps) maxOf(bufferWidth, bufferHeight) else minOf(bufferWidth, bufferHeight)

                    val screenPixelsPerBufferX = calc.scaleX * viewWidth / naturalW
                    val screenPixelsPerBufferY = calc.scaleY * viewHeight / naturalH
                    assertEquals(
                        "Distortion detected for sensor=$sensorOrientation rot=$displayRotation mode=$mode",
                        screenPixelsPerBufferX,
                        screenPixelsPerBufferY,
                        delta,
                    )
                    assertTrue(screenPixelsPerBufferX > 0f)

                    // Verify rendered bounding box against scale mode contract.
                    val rotated = calc.netRotation == 90 || calc.netRotation == 270
                    val renderedWidth = if (rotated) calc.scaleY * viewHeight else calc.scaleX * viewWidth
                    val renderedHeight = if (rotated) calc.scaleX * viewWidth else calc.scaleY * viewHeight

                    if (mode == PreviewScaleMode.CenterCrop) {
                        assertTrue("CenterCrop width must cover view", renderedWidth >= viewWidth - 0.01f)
                        assertTrue("CenterCrop height must cover view", renderedHeight >= viewHeight - 0.01f)
                    } else {
                        assertTrue("FitCenter width must fit in view", renderedWidth <= viewWidth + 0.01f)
                        assertTrue("FitCenter height must fit in view", renderedHeight <= viewHeight + 0.01f)
                    }
                }
            }
        }
    }

    @Test
    fun `16_9 landscape view with phone sensor in ROTATION_90 fills edge-to-edge upright with zero distortion`() {
        val calcFit = calculatePreviewTransform(
            sensorOrientation = 90,
            displayRotationDegrees = 90,
            mirror = false,
            viewWidth = 640,
            viewHeight = 360,
            bufferWidth = 1280,
            bufferHeight = 720,
            scaleMode = PreviewScaleMode.FitCenter,
        )
        assertEquals(270, calcFit.netRotation)
        assertEquals(360f / 640f, calcFit.scaleX, delta)
        assertEquals(640f / 360f, calcFit.scaleY, delta)

        val calcCrop = calculatePreviewTransform(
            sensorOrientation = 90,
            displayRotationDegrees = 90,
            mirror = false,
            viewWidth = 640,
            viewHeight = 360,
            bufferWidth = 1280,
            bufferHeight = 720,
            scaleMode = PreviewScaleMode.CenterCrop,
        )
        assertEquals(270, calcCrop.netRotation)
        assertEquals(360f / 640f, calcCrop.scaleX, delta)
        assertEquals(640f / 360f, calcCrop.scaleY, delta)
    }

    @Test
    fun `parseStreamDimensions parses valid resolutions and defaults gracefully`() {
        assertEquals(1280 to 720, parseStreamDimensions("1280x720"))
        assertEquals(1920 to 1080, parseStreamDimensions("1920x1080"))
        assertEquals(1920 to 1080, parseStreamDimensions("1080x1920"))
        assertEquals(3840 to 2160, parseStreamDimensions("3840x2160"))
        assertEquals(1280 to 720, parseStreamDimensions(null))
        assertEquals(1280 to 720, parseStreamDimensions(""))
        assertEquals(1280 to 720, parseStreamDimensions("auto"))
        assertEquals(1280 to 720, parseStreamDimensions("0x0"))
        assertEquals(1280 to 720, parseStreamDimensions("-1280x720"))
    }
}
