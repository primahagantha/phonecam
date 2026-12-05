package com.phonecam.camera.camera

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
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

    // ------------------------------------------------- manual ISO/shutter --

    @Test
    fun `exposure time and ISO clamp to the advertised sensor ranges`() {
        // Range as a SENSOR_INFO_EXPOSURE_TIME_RANGE would advertise (ns).
        assertEquals(100_000L, CameraController.clampExposureTimeNs(1L, 100_000L, 100_000_000L))
        assertEquals(100_000_000L, CameraController.clampExposureTimeNs(Long.MAX_VALUE, 100_000L, 100_000_000L))
        assertEquals(8_333_333L, CameraController.clampExposureTimeNs(8_333_333L, 100_000L, 100_000_000L))
        // Degenerate range passes the value through instead of throwing.
        assertEquals(42L, CameraController.clampExposureTimeNs(42L, 10L, 1L))

        assertEquals(50, CameraController.clampSensitivityIso(1, 50, 3200))
        assertEquals(3200, CameraController.clampSensitivityIso(999_999, 50, 3200))
        assertEquals(400, CameraController.clampSensitivityIso(400, 50, 3200))
        assertEquals(7, CameraController.clampSensitivityIso(7, 10, 1))
    }

    @Test
    fun `manual exposure resolution falls back to last HAL values and clamps`() {
        val timeRange = 100_000L..100_000_000L
        val isoRange = 50..3200

        // Both unrequested = auto.
        assertNull(
            CameraController.resolveManualExposure(null, null, 8_333_333L, 400, timeRange, isoRange),
        )

        // ISO only: shutter keeps the last reported exposure time.
        val isoOnly = CameraController.resolveManualExposure(null, 800, 8_333_333L, 400, timeRange, isoRange)
        assertEquals(8_333_333L, isoOnly?.exposureTimeNs)
        assertEquals(800, isoOnly?.sensitivityIso)

        // Out-of-range requests are clamped, never forwarded raw.
        val clamped = CameraController.resolveManualExposure(1L, 999_999, null, null, timeRange, isoRange)
        assertEquals(100_000L, clamped?.exposureTimeNs)
        assertEquals(3200, clamped?.sensitivityIso)
    }

    @Test
    fun `manual exposure resolution drops dimensions the camera does not advertise`() {
        val timeRange = 100_000L..100_000_000L

        // No ISO range advertised: ISO dropped, shutter still manual.
        val timeOnly = CameraController.resolveManualExposure(16_666_667L, 800, null, null, timeRange, null)
        assertEquals(16_666_667L, timeOnly?.exposureTimeNs)
        assertNull(timeOnly?.sensitivityIso)

        // Neither dimension resolvable (no ranges, no last values) = auto.
        assertNull(
            CameraController.resolveManualExposure(16_666_667L, 800, null, null, null, null),
        )

        // Requested dimension without a last value and without... shutter
        // requested but no time range: dropped, ISO from request survives.
        val isoSurvives = CameraController.resolveManualExposure(16_666_667L, 200, null, null, null, 50..3200)
        assertNull(isoSurvives?.exposureTimeNs)
        assertEquals(200, isoSurvives?.sensitivityIso)
    }
}
