package com.phonecam.camera.transport

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicInteger

class DiscoveryRateLimiterTest {

    @Test
    fun `enforces max 2 replies per second per IP and resets after window`() {
        val limiter = ProbeRateLimiter(maxRepliesPerWindow = 2, windowMs = 1000L)
        assertTrue(limiter.allow("192.168.1.10", nowMs = 1000L))
        assertTrue(limiter.allow("192.168.1.10", nowMs = 1100L))
        assertFalse(limiter.allow("192.168.1.10", nowMs = 1200L))
        // Different IP is unaffected.
        assertTrue(limiter.allow("192.168.1.11", nowMs = 1200L))
        // After window elapses, allowed again.
        assertTrue(limiter.allow("192.168.1.10", nowMs = 2000L))
    }

    @Test
    fun `concurrent requests never exceed per-IP window limit`() {
        val limiter = ProbeRateLimiter(maxRepliesPerWindow = 2, windowMs = 1000L)
        val threads = 8
        val pool = Executors.newFixedThreadPool(threads)
        val start = CountDownLatch(1)
        val done = CountDownLatch(threads)
        val allowedCount = AtomicInteger(0)

        repeat(threads) {
            pool.execute {
                try {
                    start.await()
                    if (limiter.allow("10.0.0.5", nowMs = 5000L)) {
                        allowedCount.incrementAndGet()
                    }
                } finally {
                    done.countDown()
                }
            }
        }
        start.countDown()
        done.await()
        pool.shutdown()

        assertEquals(2, allowedCount.get())
    }
}
