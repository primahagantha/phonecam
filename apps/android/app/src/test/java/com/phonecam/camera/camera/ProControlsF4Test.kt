package com.phonecam.camera.camera

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * F-4 (pro-and-p1) pure-logic tests: manual white-balance CCM gains,
 * manual ISO/shutter clamping, and preview-tap metering conversion.
 * Follows the pure-helper precedent of [ProCameraControlsTest] and
 * `CameraPreviewTransformTest` (no device, no Android framework calls).
 */
class ProControlsF4Test {

    // ---------------------------------------------------------------- CCM --

    @Test
    fun `kelvin gains are neutral at D65 daylight`() {
        val gains = CameraController.kelvinToColorGains(6500)
        assertEquals(1.0f, gains.red, 0.0001f)
        assertEquals(1.0f, gains.greenEven, 0.0001f)
        assertEquals(1.0f, gains.greenOdd, 0.0001f)
        assertEquals(1.0f, gains.blue, 0.0001f)
    }

    @Test
    fun `kelvin gains preserve the previous curve endpoints`() {
        val warm = CameraController.kelvinToColorGains(2000)
        assertEquals(1.0f, warm.red, 0.0001f)
        assertEquals(2.8f, warm.blue, 0.0001f)

        val cool = CameraController.kelvinToColorGains(10000)
        assertEquals(2.5f, cool.red, 0.0001f)
        assertEquals(1.0f, cool.blue, 0.0001f)
    }

    @Test
    fun `kelvin blue-to-red ratio decreases monotonically with temperature`() {
        val kelvins = listOf(2000, 3500, 5000, 6500, 8000, 10000)
        val ratios = kelvins.map { k ->
            val g = CameraController.kelvinToColorGains(k)
            assertEquals(1.0f, g.greenEven, 0.0001f)
            assertEquals(1.0f, g.greenOdd, 0.0001f)
            g.blue / g.red
        }
        for (i in 1 until ratios.size) {
            assertTrue(
                "blue/red must not rise: ${ratios[i - 1]} -> ${ratios[i]} at ${kelvins[i]}K",
                ratios[i] < ratios[i - 1],
            )
        }
        // Warm presets boost only blue, cool presets boost only red:
        // no channel is pushed above neutral on both sides at once.
        assertEquals(1.0f, CameraController.kelvinToColorGains(5000).red, 0.0001f)
        assertEquals(1.0f, CameraController.kelvinToColorGains(8000).blue, 0.0001f)
    }
}
