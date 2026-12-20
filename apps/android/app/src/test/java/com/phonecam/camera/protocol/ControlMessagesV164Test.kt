package com.phonecam.camera.protocol

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ControlMessagesV164Test {

    @Test
    fun `parses set_focus_region with coordinates and auto_ae`() {
        val payload = """{"t":"set_focus_region","x":0.42,"y":0.35,"w":0.25,"h":0.30,"auto_ae":false}"""
            .toByteArray(Charsets.UTF_8)
        val decoded = ControlCodec.decodeDesktop(payload) as? DesktopMessage.SetFocusRegion
        assertNotNull(decoded)
        assertEquals(0.42f, decoded!!.x!!, 1e-4f)
        assertEquals(0.35f, decoded.y!!, 1e-4f)
        assertEquals(0.25f, decoded.w!!, 1e-4f)
        assertEquals(0.30f, decoded.h!!, 1e-4f)
        assertEquals(false, decoded.autoAe)
    }

    @Test
    fun `parses set_focus_region reset with nulls`() {
        val payload = """{"t":"set_focus_region"}""".toByteArray(Charsets.UTF_8)
        val decoded = ControlCodec.decodeDesktop(payload) as? DesktopMessage.SetFocusRegion
        assertNotNull(decoded)
        assertNull(decoded!!.x)
        assertNull(decoded.y)
        assertNull(decoded.w)
        assertNull(decoded.h)
        assertTrue(decoded.autoAe)
    }

    @Test
    fun `parses request_keyframe command`() {
        val payload = """{"t":"request_keyframe"}""".toByteArray(Charsets.UTF_8)
        val decoded = ControlCodec.decodeDesktop(payload)
        assertEquals(DesktopMessage.RequestKeyframe, decoded)
    }
}
