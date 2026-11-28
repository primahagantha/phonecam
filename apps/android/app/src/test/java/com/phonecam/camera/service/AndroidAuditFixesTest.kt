package com.phonecam.camera.service

import android.content.Intent
import com.phonecam.camera.session.SessionIntents
import com.phonecam.camera.session.snapOrientationDegrees
import com.phonecam.camera.ui.ScreenMode
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class AndroidAuditFixesTest {

    @Test
    fun `isLoopbackHost only accepts loopback addresses`() {
        assertTrue(CameraStreamService.isLoopbackHost("127.0.0.1"))
        assertTrue(CameraStreamService.isLoopbackHost("localhost"))
        assertTrue(CameraStreamService.isLoopbackHost("LOCALHOST"))
        assertTrue(CameraStreamService.isLoopbackHost("::1"))
        assertTrue(CameraStreamService.isLoopbackHost(" 127.0.0.1 "))

        assertFalse(CameraStreamService.isLoopbackHost("192.168.1.50"))
        assertFalse(CameraStreamService.isLoopbackHost("10.0.0.1"))
        assertFalse(CameraStreamService.isLoopbackHost(""))
        assertFalse(CameraStreamService.isLoopbackHost(null))
    }

    @Test
    fun `external intents without internal token are restricted to loopback hosts`() {
        val externalLanIntent = Intent(SessionIntents.ACTION_CONNECT_MANUAL).apply {
            putExtra(SessionIntents.EXTRA_HOST, "192.168.1.50")
        }
        assertFalse(CameraStreamService.isAuthorizedConnectTarget(externalLanIntent, "192.168.1.50"))

        val externalLoopbackIntent = Intent(SessionIntents.ACTION_CONNECT_MANUAL).apply {
            putExtra(SessionIntents.EXTRA_HOST, "127.0.0.1")
        }
        assertTrue(CameraStreamService.isAuthorizedConnectTarget(externalLoopbackIntent, "127.0.0.1"))

        val forgedTokenIntent = Intent(SessionIntents.ACTION_CONNECT_TOKEN).apply {
            putExtra(SessionIntents.EXTRA_INTERNAL_TOKEN, "forged-token")
            putExtra(SessionIntents.EXTRA_HOST, "192.168.1.50")
        }
        assertFalse(CameraStreamService.isAuthorizedConnectTarget(forgedTokenIntent, "192.168.1.50"))
    }

    @Test
    fun `screen modes black and dim keep FLAG_KEEP_SCREEN_ON active`() {
        assertTrue(ScreenMode.KEEP_ON.keepScreenOn)
        assertTrue(ScreenMode.DIM.keepScreenOn)
        assertTrue(ScreenMode.BLACK.keepScreenOn)
    }

    @Test
    fun `snapOrientationDegrees snaps physical angles to right angles`() {
        assertNull(snapOrientationDegrees(-1))
        assertEquals(0, snapOrientationDegrees(0))
        assertEquals(0, snapOrientationDegrees(350))
        assertEquals(90, snapOrientationDegrees(45))
        assertEquals(90, snapOrientationDegrees(90))
        assertEquals(180, snapOrientationDegrees(180))
        assertEquals(270, snapOrientationDegrees(270))
    }

    @Test
    fun `availableResolutionPills and maxFpsForSelectedResolution reflect per-size capabilities`() {
        val cam = com.phonecam.camera.protocol.CameraInfo(
            id = "0",
            facing = "back",
            resolutions = listOf("3840x2160", "1920x1080", "1280x720", "640x480"),
            fps = listOf(24, 30, 60),
            torch = true,
            focus = true,
            zoom = true,
            exposure = true,
            whiteBalance = true,
            minZoom = 1f,
            maxZoom = 4f,
            orientationDegrees = 90,
            resolutionMaxFps = mapOf(
                "3840x2160" to 30,
                "1920x1080" to 60,
                "1280x720" to 60,
                "640x480" to 30,
            ),
            highSpeedSizes = listOf("1280x720"),
        )
        val pills = com.phonecam.camera.ui.components.availableResolutionPills(cam)
        assertEquals(listOf("auto", "3840x2160", "1920x1080", "1280x720", "640x480"), pills.map { it.wireValue })
        assertEquals(30, com.phonecam.camera.ui.components.maxFpsForSelectedResolution(cam, "3840x2160"))
        assertEquals(60, com.phonecam.camera.ui.components.maxFpsForSelectedResolution(cam, "1920x1080"))
        assertEquals(60, com.phonecam.camera.ui.components.maxFpsForSelectedResolution(cam, "auto"))
    }
}
