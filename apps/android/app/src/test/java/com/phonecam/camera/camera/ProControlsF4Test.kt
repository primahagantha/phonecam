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
    @Test
    fun `raw face metering respects encoded aspect and zoom bounds`() {
        for (frame in listOf(SensorMeteringRect(0,0,4000,3000), SensorMeteringRect(1000,750,3000,2250))) {
            for (width in listOf(1440,1920)) {
                val inset = ((frame.height - frame.width * 1080 / width) / 2 + 1) and -2
                for (x in listOf(0f, 0.5f, 1f)) for (y in listOf(0f, 0.5f, 1f)) {
                    val r = CameraController.remoteSensorRect(frame,width,1080,x,y,0.2f)
                    assertTrue(r.left >= frame.left && r.right <= frame.right)
                    assertTrue(r.top >= frame.top + inset && r.bottom <= frame.bottom - inset)
                    if (x == 0f) assertEquals(frame.left,r.left)
                    if (y == 0f) assertEquals(frame.top + inset,r.top)
                    if (x == 1f) assertEquals(frame.right,r.right)
                    if (y == 1f) assertEquals(frame.bottom - inset,r.bottom)
                }
            }
        }
    }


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

    // ------------------------------------------------------- tap-to-focus --

    private fun tapRect(
        u: Float,
        v: Float,
        mirror: Boolean = false,
        displayRotation: Int = 0,
        sensorOrientation: Int = 90,
        frame: SensorMeteringRect = SensorMeteringRect(0, 0, 4000, 3000),
        active: SensorMeteringRect = SensorMeteringRect(0, 0, 4000, 3000),
    ): SensorMeteringRect = CameraController.tapNormalizedToSensorRect(
        tapU = u,
        tapV = v,
        mirror = mirror,
        displayRotationDegrees = displayRotation,
        sensorOrientationDegrees = sensorOrientation,
        frameLeft = frame.left,
        frameTop = frame.top,
        frameRight = frame.right,
        frameBottom = frame.bottom,
        activeLeft = active.left,
        activeTop = active.top,
        activeRight = active.right,
        activeBottom = active.bottom,
    )

    @Test
    fun `quarter turns round to nearest clockwise quarter`() {
        assertEquals(0, CameraController.quarterTurnsClockwise(0))
        assertEquals(1, CameraController.quarterTurnsClockwise(90))
        assertEquals(2, CameraController.quarterTurnsClockwise(180))
        assertEquals(3, CameraController.quarterTurnsClockwise(270))
        assertEquals(3, CameraController.quarterTurnsClockwise(-90))
        assertEquals(1, CameraController.quarterTurnsClockwise(-270))
        assertEquals(1, CameraController.quarterTurnsClockwise(450))
        assertEquals(0, CameraController.quarterTurnsClockwise(359))
    }

    @Test
    fun `center tap maps to the frame center under every rotation`() {
        for (display in listOf(0, 90, 180, 270)) {
            for (sensor in listOf(0, 90, 180, 270)) {
                for (mirror in listOf(false, true)) {
                    val rect = tapRect(0.5f, 0.5f, mirror, display, sensor)
                    assertEquals("display=$display sensor=$sensor mirror=$mirror", 1600, rect.left)
                    assertEquals("display=$display sensor=$sensor mirror=$mirror", 1200, rect.top)
                    assertEquals(2400, rect.right)
                    assertEquals(1800, rect.bottom)
                }
            }
        }
    }

    @Test
    fun `portrait rear tap corners map through sensor orientation 90`() {
        // Displayed top-left is the sensor's bottom-left when the platform
        // rotates the landscape sensor buffer 90 CW into portrait.
        val topLeft = tapRect(0f, 0f, displayRotation = 0, sensorOrientation = 90)
        assertEquals(SensorMeteringRect(0, 2400, 800, 3000), topLeft)

        val bottomRight = tapRect(1f, 1f, displayRotation = 0, sensorOrientation = 90)
        assertEquals(SensorMeteringRect(3200, 0, 4000, 600), bottomRight)
    }

    @Test
    fun `landscape display rotation composes with sensor orientation`() {
        // Holding the phone rotated 90: displayed top-left lands on the
        // sensor top-left for a 90-degree rear sensor.
        val rect = tapRect(0f, 0f, displayRotation = 90, sensorOrientation = 90)
        assertEquals(SensorMeteringRect(0, 0, 800, 600), rect)
    }

    @Test
    fun `front camera mirror flips the tap before rotation`() {
        // Front sensor (270), mirrored preview, tap at displayed top-left:
        // mirror moves it to the right edge, then -270 rotation lands it on
        // the sensor bottom-right corner.
        val rect = tapRect(0f, 0f, mirror = true, displayRotation = 0, sensorOrientation = 270)
        assertEquals(SensorMeteringRect(3200, 2400, 4000, 3000), rect)
    }

    @Test
    fun `tap inside a crop frame is offset by the crop origin`() {
        val crop = SensorMeteringRect(1000, 500, 3000, 2000)
        val rect = tapRect(0.5f, 0.5f, frame = crop)
        assertEquals(SensorMeteringRect(1800, 1100, 2200, 1400), rect)
    }

    @Test
    fun `tap rects stay even-aligned and inside the active array`() {
        val taps = listOf(0f to 0f, 1f to 0f, 0f to 1f, 1f to 1f, 0.37f to 0.73f, -0.5f to 2f)
        for ((u, v) in taps) {
            for (display in listOf(0, 90, 180, 270)) {
                for (sensor in listOf(0, 90, 180, 270)) {
                    val rect = tapRect(u, v, mirror = display == 180, displayRotation = display, sensorOrientation = sensor)
                    val ctx = "tap=($u,$v) display=$display sensor=$sensor rect=$rect"
                    assertTrue(ctx, rect.left >= 0 && rect.top >= 0)
                    assertTrue(ctx, rect.right <= 4000 && rect.bottom <= 3000)
                    assertTrue(ctx, rect.width >= 2 && rect.height >= 2)
                    assertEquals(ctx, 0, rect.width % 2)
                    assertEquals(ctx, 0, rect.height % 2)
                    assertEquals(ctx, 0, rect.left % 2)
                    assertEquals(ctx, 0, rect.top % 2)
                }
            }
        }
        // Non-finite taps fall back to the frame center instead of propagating NaN.
        val nanRect = tapRect(Float.NaN, Float.NaN)
        assertEquals(SensorMeteringRect(1600, 1200, 2400, 1800), nanRect)
    }
}
