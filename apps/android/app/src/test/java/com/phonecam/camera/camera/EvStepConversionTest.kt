package com.phonecam.camera.camera

import org.junit.Assert.assertEquals
import org.junit.Test

/**
 * PM-4B: the desktop sends exposure in whole EV, but Camera2 counts AE
 * compensation in steps of CONTROL_AE_COMPENSATION_STEP (commonly 1/3 or
 * 1/2 EV). These pin the conversion [CameraController.setExposure] applies
 * so the value the label promises (+2 EV) is the value that takes effect.
 */
class EvStepConversionTest {

    @Test
    fun `whole EV converts to steps on a one-third EV device`() {
        // Step 1/3 EV: +2 EV must become +6 steps, not +2.
        assertEquals(6, CameraController.evToAeSteps(ev = 2, stepNumerator = 1, stepDenominator = 3))
        assertEquals(-6, CameraController.evToAeSteps(ev = -2, stepNumerator = 1, stepDenominator = 3))
        assertEquals(3, CameraController.evToAeSteps(ev = 1, stepNumerator = 1, stepDenominator = 3))
        assertEquals(0, CameraController.evToAeSteps(ev = 0, stepNumerator = 1, stepDenominator = 3))
    }

    @Test
    fun `whole EV converts to steps on a half EV device`() {
        // Step 1/2 EV: +2 EV must become +4 steps.
        assertEquals(4, CameraController.evToAeSteps(ev = 2, stepNumerator = 1, stepDenominator = 2))
        assertEquals(-2, CameraController.evToAeSteps(ev = -1, stepNumerator = 1, stepDenominator = 2))
    }

    @Test
    fun `missing or invalid step falls back to steps equal EV`() {
        assertEquals(2, CameraController.evToAeSteps(ev = 2, stepNumerator = 0, stepDenominator = 0))
        assertEquals(-1, CameraController.evToAeSteps(ev = -1, stepNumerator = 1, stepDenominator = 0))
        assertEquals(1, CameraController.evToAeSteps(ev = 1, stepNumerator = 0, stepDenominator = 3))
    }

    @Test
    fun `converted steps clamp to the device compensation range`() {
        // A +2 EV request (6 steps on a 1/3-step device) against a range
        // that only reaches +4 steps: the applied value is the clamped one.
        val steps = CameraController.evToAeSteps(ev = 2, stepNumerator = 1, stepDenominator = 3)
        assertEquals(4, CameraController.clampAeSteps(steps, lower = -3, upper = 4))
        assertEquals(-3, CameraController.clampAeSteps(steps = -9, lower = -3, upper = 4))
        assertEquals(2, CameraController.clampAeSteps(steps = 2, lower = -3, upper = 4))
    }
}
