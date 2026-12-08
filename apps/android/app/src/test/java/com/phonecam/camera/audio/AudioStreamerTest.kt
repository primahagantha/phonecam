package com.phonecam.camera.audio

import android.content.Context
import android.content.ContextWrapper
import android.content.SharedPreferences
import com.phonecam.camera.data.IdentityStore
import com.phonecam.camera.transport.DialResult
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicReference

class AudioStreamerTest {

    private fun testIdentity(): IdentityStore {
        val prefs = object : SharedPreferences {
            override fun getAll(): MutableMap<String, *> = mutableMapOf<String, Any>()
            override fun getString(key: String?, defValue: String?): String? = defValue
            override fun getStringSet(key: String?, defValues: MutableSet<String>?): MutableSet<String>? = defValues
            override fun getInt(key: String?, defValue: Int): Int = defValue
            override fun getLong(key: String?, defValue: Long): Long = defValue
            override fun getFloat(key: String?, defValue: Float): Float = defValue
            override fun getBoolean(key: String?, defValue: Boolean): Boolean = defValue
            override fun contains(key: String?): Boolean = false
            override fun edit(): SharedPreferences.Editor = throw UnsupportedOperationException()
            override fun registerOnSharedPreferenceChangeListener(
                listener: SharedPreferences.OnSharedPreferenceChangeListener?,
            ) = Unit
            override fun unregisterOnSharedPreferenceChangeListener(
                listener: SharedPreferences.OnSharedPreferenceChangeListener?,
            ) = Unit
        }
        val ctx = object : ContextWrapper(null) {
            override fun getApplicationContext(): Context = this
            override fun getSharedPreferences(name: String?, mode: Int): SharedPreferences = prefs
        }
        return IdentityStore(ctx)
    }

    @Test
    fun `stop joins worker thread and generation token prevents stale finally from clobbering restarted session`() {
        val firstDialEntered = CountDownLatch(1)
        val firstWorkerExited = AtomicBoolean(false)
        val secondDialEntered = CountDownLatch(1)
        val releaseSecondDial = CountDownLatch(1)
        val dialAttempt = AtomicInteger(0)
        val workerThreads = mutableListOf<Thread>()
        val firstThreadRef = AtomicReference<Thread?>(null)

        val streamer = AudioStreamer(testIdentity()).apply {
            dialer = { _, _ ->
                val attempt = dialAttempt.incrementAndGet()
                val current = Thread.currentThread()
                synchronized(workerThreads) { workerThreads += current }
                if (attempt == 1) {
                    firstThreadRef.set(current)
                    firstDialEntered.countDown()
                    try {
                        Thread.sleep(5_000L)
                    } catch (_: InterruptedException) {
                        // Interrupted by stop(); simulate slow cleanup before exit
                        Thread.sleep(80L)
                    } finally {
                        firstWorkerExited.set(true)
                    }
                    DialResult.Failed("stopped")
                } else {
                    secondDialEntered.countDown()
                    releaseSecondDial.await(5, TimeUnit.SECONDS)
                    DialResult.Failed("done")
                }
            }
        }

        streamer.start("127.0.0.1", 48721)
        assertTrue("first dial should enter", firstDialEntered.await(3, TimeUnit.SECONDS))
        assertTrue("streamer should be marked running", streamer.isStreaming)

        // stop() must join the worker thread before returning.
        streamer.stop()
        assertTrue("stop() must join workerThread to completion", firstWorkerExited.get())
        assertFalse("first workerThread must not be alive after stop()", firstThreadRef.get()!!.isAlive)
        assertFalse("streamer should be stopped after stop()", streamer.isStreaming)

        // Rapid restart must stay running and never be clobbered by prior cleanup.
        streamer.start("127.0.0.1", 48721)
        assertTrue("second dial should enter", secondDialEntered.await(3, TimeUnit.SECONDS))
        assertTrue("restarted session must remain streaming", streamer.isStreaming)

        // Exercise rapid stop/start cycles back-to-back.
        releaseSecondDial.countDown()
        streamer.stop()
        assertFalse(streamer.isStreaming)

        repeat(5) {
            streamer.start("127.0.0.1", 48721)
            streamer.stop()
            assertFalse(streamer.isStreaming)
        }
    }

    @Test
    fun `writeAudioPacket frames PCM with 20B big-endian PCMA header and monotonic ptsUs`() {
        assertEquals(100L, AudioStreamer.computeMonotonicPtsUs(100L, 50L))
        assertEquals(101L, AudioStreamer.computeMonotonicPtsUs(90L, 100L))
        assertEquals(101L, AudioStreamer.computeMonotonicPtsUs(100L, 100L))

        val pcm = byteArrayOf(0x11, 0x22, 0x33, 0x44, 0x55, 0x66)
        val packetBuf = ByteArray(com.phonecam.camera.protocol.Proto.AUDIO_HEADER_SIZE + pcm.size)
        val out = java.io.ByteArrayOutputStream()
        com.phonecam.camera.protocol.Framing.writeAudioPacket(
            output = out,
            flags = com.phonecam.camera.protocol.AudioFlags.NONE,
            channels = 1,
            ptsUs = 42_000L,
            pcmPayload = pcm,
            packetBuffer = packetBuf,
            flush = true,
        )
        val bytes = out.toByteArray()
        org.junit.Assert.assertEquals(26, bytes.size)
        val buf = java.nio.ByteBuffer.wrap(bytes).order(java.nio.ByteOrder.BIG_ENDIAN)
        org.junit.Assert.assertEquals(com.phonecam.camera.protocol.Proto.AUDIO_MAGIC, buf.int)
        org.junit.Assert.assertEquals(0, buf.get().toInt())
        org.junit.Assert.assertEquals(1, buf.get().toInt())
        org.junit.Assert.assertEquals(0, buf.short.toInt())
        org.junit.Assert.assertEquals(42_000L, buf.long)
        org.junit.Assert.assertEquals(6, buf.int)
        val trailing = ByteArray(6).also { buf.get(it) }
        org.junit.Assert.assertArrayEquals(pcm, trailing)
    }
}
