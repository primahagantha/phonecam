package com.phonecam.camera.data

import android.content.Context
import android.content.ContextWrapper
import android.content.SharedPreferences
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import java.util.Collections
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger

class IdentityStoreTest {

    private class InMemorySharedPreferences : SharedPreferences {
        private val lock = Any()
        private val data = ConcurrentHashMap<String, Any>()
        val commitCalls = AtomicInteger(0)
        val applyCalls = AtomicInteger(0)

        override fun getAll(): MutableMap<String, *> = synchronized(lock) { HashMap(data) }

        override fun getString(key: String?, defValue: String?): String? =
            synchronized(lock) { (data[key] as? String) ?: defValue }

        @Suppress("UNCHECKED_CAST")
        override fun getStringSet(key: String?, defValues: MutableSet<String>?): MutableSet<String>? =
            synchronized(lock) { (data[key] as? Set<String>)?.toMutableSet() ?: defValues }

        override fun getInt(key: String?, defValue: Int): Int =
            synchronized(lock) { (data[key] as? Int) ?: defValue }

        override fun getLong(key: String?, defValue: Long): Long =
            synchronized(lock) { (data[key] as? Long) ?: defValue }

        override fun getFloat(key: String?, defValue: Float): Float =
            synchronized(lock) { (data[key] as? Float) ?: defValue }

        override fun getBoolean(key: String?, defValue: Boolean): Boolean =
            synchronized(lock) { (data[key] as? Boolean) ?: defValue }

        override fun contains(key: String?): Boolean =
            synchronized(lock) { key != null && data.containsKey(key) }

        override fun edit(): SharedPreferences.Editor = InMemoryEditor()

        override fun registerOnSharedPreferenceChangeListener(
            listener: SharedPreferences.OnSharedPreferenceChangeListener?,
        ) = Unit

        override fun unregisterOnSharedPreferenceChangeListener(
            listener: SharedPreferences.OnSharedPreferenceChangeListener?,
        ) = Unit

        private inner class InMemoryEditor : SharedPreferences.Editor {
            private val ops = mutableListOf<() -> Unit>()

            override fun putString(key: String?, value: String?): SharedPreferences.Editor = apply {
                if (key != null) {
                    ops += { if (value == null) data.remove(key) else data[key] = value }
                }
            }

            override fun putStringSet(key: String?, values: MutableSet<String>?): SharedPreferences.Editor = apply {
                if (key != null) {
                    val copy = values?.toSet()
                    ops += { if (copy == null) data.remove(key) else data[key] = copy }
                }
            }

            override fun putInt(key: String?, value: Int): SharedPreferences.Editor = apply {
                if (key != null) ops += { data[key] = value }
            }

            override fun putLong(key: String?, value: Long): SharedPreferences.Editor = apply {
                if (key != null) ops += { data[key] = value }
            }

            override fun putFloat(key: String?, value: Float): SharedPreferences.Editor = apply {
                if (key != null) ops += { data[key] = value }
            }

            override fun putBoolean(key: String?, value: Boolean): SharedPreferences.Editor = apply {
                if (key != null) ops += { data[key] = value }
            }

            override fun remove(key: String?): SharedPreferences.Editor = apply {
                if (key != null) ops += { data.remove(key) }
            }

            override fun clear(): SharedPreferences.Editor = apply {
                ops += { data.clear() }
            }

            override fun commit(): Boolean {
                commitCalls.incrementAndGet()
                flush()
                return true
            }

            override fun apply() {
                applyCalls.incrementAndGet()
                flush()
            }

            private fun flush() {
                synchronized(lock) {
                    for (op in ops) op()
                }
            }
        }
    }

    private class FakeContext(private val prefs: SharedPreferences) : ContextWrapper(null) {
        override fun getApplicationContext(): Context = this
        override fun getSharedPreferences(name: String?, mode: Int): SharedPreferences = prefs
    }

    @Test
    fun `nextClientNonce is synchronized, commits synchronously, and yields 100 percent unique monotonic nonces`() {
        val prefs = InMemorySharedPreferences()
        val store = IdentityStore(FakeContext(prefs))

        val threadCount = 8
        val iterationsPerThread = 250
        val totalCalls = threadCount * iterationsPerThread
        val startGate = CountDownLatch(1)
        val doneGate = CountDownLatch(threadCount)
        val allNonces = Collections.synchronizedList(ArrayList<Long>(totalCalls))
        val perThreadFailures = Collections.synchronizedList(ArrayList<String>())

        val pool = Executors.newFixedThreadPool(threadCount)
        try {
            repeat(threadCount) { threadIdx ->
                pool.execute {
                    try {
                        startGate.await()
                        var prev = 0L
                        repeat(iterationsPerThread) { iter ->
                            val next = store.nextClientNonce()
                            if (next <= prev) {
                                perThreadFailures += "thread $threadIdx iter $iter: $next <= $prev"
                            }
                            prev = next
                            allNonces += next
                        }
                    } catch (t: Throwable) {
                        perThreadFailures += "thread $threadIdx threw ${t.javaClass.simpleName}: ${t.message}"
                    } finally {
                        doneGate.countDown()
                    }
                }
            }

            startGate.countDown()
            assertTrue("timed out awaiting concurrent nonce generation", doneGate.await(15, TimeUnit.SECONDS))
        } finally {
            pool.shutdownNow()
        }

        assertTrue("per-thread monotonicity failures: $perThreadFailures", perThreadFailures.isEmpty())
        assertEquals(totalCalls, allNonces.size)
        assertEquals("expected 100% unique nonces", totalCalls, allNonces.toSet().size)
        assertEquals(totalCalls, prefs.commitCalls.get())
        assertEquals(0, prefs.applyCalls.get())
        assertEquals(allNonces.max(), prefs.getLong("clientNonce", 0L))
    }
}
