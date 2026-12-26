package com.phonecam.camera.audio

import android.annotation.SuppressLint
import android.media.AudioFormat
import android.media.AudioRecord
import android.media.AudioTimestamp
import android.media.MediaRecorder
import android.util.Log
import com.phonecam.camera.data.IdentityStore
import com.phonecam.camera.protocol.AudioFlags
import com.phonecam.camera.protocol.ChannelRole
import com.phonecam.camera.protocol.Framing
import com.phonecam.camera.protocol.Proto
import com.phonecam.camera.transport.DialResult
import com.phonecam.camera.transport.PeerConnection
import java.io.IOException
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong

/**
 * Streams real microphone PCM audio from Android to Desktop over a dedicated TLS 1.3 connection.
 *
 * Multiplexed alongside video and control via [ChannelRole.AUDIO] (wire role 3).
 * Captures 16-bit mono PCM at 48000Hz (or 16000Hz fallback) using [AudioRecord],
 * framing each sample chunk with a 20-byte big-endian `PCMA` header (`pts_us` + `payload_len`).
 */
class AudioStreamer(
    private val identity: IdentityStore,
    private val context: android.content.Context? = null,
    private val certPinProvider: () -> String? = { identity.pairedTlsCertSha256 },
    private val onSampleRateChanged: ((Int?) -> Unit)? = null,
) {
    internal var dialer: (String, Int) -> DialResult = { host, port ->
        PeerConnection.dialAsKnownDevice(
            identity = identity,
            host = host,
            port = port,
            role = ChannelRole.AUDIO,
            expectedCertSha256 = certPinProvider(),
        )
    }

    private val running = AtomicBoolean(false)
    private val lifecycleLock = Any()
    private val stateLock = Any()
    private val sessionGeneration = AtomicLong(0L)
    private var workerThread: Thread? = null
    private var activeConnection: PeerConnection? = null
    private var activeRecord: AudioRecord? = null

    @Volatile
    var activeSampleRate: Int? = null
        private set

    val isStreaming: Boolean
        get() = running.get()

    /**
     * Starts audio streaming to the desktop at [host]:[port].
     */
    fun start(host: String, port: Int) {
        synchronized(lifecycleLock) {
            val threadToJoin: Thread?
            synchronized(stateLock) {
                if (running.get()) {
                    Log.d(TAG, "AudioStreamer already running")
                    return
                }
                threadToJoin = workerThread
            }
            if (threadToJoin != null && threadToJoin.isAlive && Thread.currentThread() !== threadToJoin) {
                threadToJoin.interrupt()
                runCatching { threadToJoin.join() }
            }
            synchronized(stateLock) {
                if (running.get()) {
                    Log.d(TAG, "AudioStreamer already running")
                    return
                }
                val generation = sessionGeneration.incrementAndGet()
                running.set(true)
                val thread = Thread({
                    runAudioLoop(host, port, generation)
                }, "PhoneCam-AudioStreamer")
                thread.isDaemon = true
                workerThread = thread
                thread.start()
            }
        }
    }

    /**
     * Gracefully stops audio streaming, closing the TCP connection, releasing the [AudioRecord],
     * and joining the worker thread so a subsequent [start] cannot race with teardown.
     */
    fun stop() {
        synchronized(lifecycleLock) {
            val connToClose: PeerConnection?
            val recordToRelease: AudioRecord?
            val threadToJoin: Thread?
            var notifyRateCleared = false
            synchronized(stateLock) {
                val wasRunning = running.getAndSet(false)
                threadToJoin = workerThread
                if (!wasRunning && threadToJoin == null) {
                    return
                }
                sessionGeneration.incrementAndGet()
                Log.i(TAG, "Stopping audio streamer...")
                connToClose = activeConnection
                recordToRelease = activeRecord
                activeConnection = null
                activeRecord = null
                if (activeSampleRate != null) {
                    activeSampleRate = null
                    notifyRateCleared = true
                }
                workerThread = null
            }
            if (notifyRateCleared) {
                runCatching { onSampleRateChanged?.invoke(null) }
            }
            runCatching { connToClose?.close() }
            runCatching {
                recordToRelease?.stop()
                recordToRelease?.release()
            }
            if (threadToJoin != null && Thread.currentThread() !== threadToJoin) {
                threadToJoin.interrupt()
                runCatching { threadToJoin.join() }
            }
        }
    }

    @SuppressLint("MissingPermission")
    private fun runAudioLoop(host: String, port: Int, generation: Long) {
        if (context != null && androidx.core.content.ContextCompat.checkSelfPermission(
                context,
                android.Manifest.permission.RECORD_AUDIO,
            ) != android.content.pm.PackageManager.PERMISSION_GRANTED
        ) {
            Log.w(TAG, "AudioStreamer: android.permission.RECORD_AUDIO not granted; aborting")
            synchronized(stateLock) {
                if (sessionGeneration.get() == generation) {
                    running.set(false)
                    if (workerThread === Thread.currentThread()) {
                        workerThread = null
                    }
                }
            }
            return
        }

        Log.i(TAG, "Connecting audio channel to $host:$port (role=AUDIO)...")
        val dialResult = dialer(host, port)

        if (dialResult !is DialResult.Ok) {
            Log.w(TAG, "Audio channel dial failed: $dialResult")
            synchronized(stateLock) {
                if (sessionGeneration.get() == generation) {
                    running.set(false)
                    if (workerThread === Thread.currentThread()) {
                        workerThread = null
                    }
                }
            }
            return
        }

        val connection = dialResult.connection
        val stillActiveAfterDial = synchronized(stateLock) {
            if (sessionGeneration.get() != generation || !running.get()) {
                false
            } else {
                activeConnection = connection
                true
            }
        }
        if (!stillActiveAfterDial) {
            runCatching { connection.close() }
            return
        }

        var audioRecord: AudioRecord? = null
        try {
            var sampleRate = 48000
            var minBuf = AudioRecord.getMinBufferSize(
                sampleRate,
                AudioFormat.CHANNEL_IN_MONO,
                AudioFormat.ENCODING_PCM_16BIT,
            )
            if (minBuf <= 0) {
                sampleRate = 16000
                minBuf = AudioRecord.getMinBufferSize(
                    sampleRate,
                    AudioFormat.CHANNEL_IN_MONO,
                    AudioFormat.ENCODING_PCM_16BIT,
                )
            }
            if (minBuf <= 0) {
                Log.w(TAG, "AudioRecord.getMinBufferSize failed for both 48kHz and 16kHz (minBuf=$minBuf)")
                return
            }
            val recordBufferSize = maxOf(minBuf * 2, 4096)
            val record = AudioRecord(
                MediaRecorder.AudioSource.MIC,
                sampleRate,
                AudioFormat.CHANNEL_IN_MONO,
                AudioFormat.ENCODING_PCM_16BIT,
                recordBufferSize,
            )

            if (record.state != AudioRecord.STATE_INITIALIZED) {
                Log.w(TAG, "AudioRecord failed to initialize (state=${record.state})")
                record.release()
                return
            }

            record.startRecording()
            audioRecord = record
            val registered = synchronized(stateLock) {
                if (sessionGeneration.get() != generation || !running.get()) {
                    false
                } else {
                    activeRecord = record
                    activeSampleRate = sampleRate
                    true
                }
            }
            if (!registered) {
                return
            }
            runCatching { onSampleRateChanged?.invoke(sampleRate) }
            Log.i(TAG, "AudioRecord started at ${sampleRate}Hz mono 16-bit PCM")

            // Buffer pools: reuse pre-allocated ByteArrays and AudioTimestamp to keep the audio hot path zero-alloc.
            val chunkBuffer = ByteArray(CHUNK_SIZE)
            val sendBuffer = ByteArray(CHUNK_SIZE + 2)
            val packetBuffer = ByteArray(Proto.AUDIO_HEADER_SIZE + CHUNK_SIZE + 2)
            val audioTimestamp = AudioTimestamp()
            var totalSamplesRead = 0L
            var lastPtsUs = -1L
            var hasCarryByte = false
            var carryByte: Byte = 0

            while (running.get() && sessionGeneration.get() == generation && connection.isOpen) {
                val bytesRead = record.read(chunkBuffer, 0, chunkBuffer.size)
                if (bytesRead > 0) {
                    val srcOffset = if (hasCarryByte) {
                        sendBuffer[0] = carryByte
                        System.arraycopy(chunkBuffer, 0, sendBuffer, 1, bytesRead)
                        hasCarryByte = false
                        bytesRead + 1
                    } else {
                        System.arraycopy(chunkBuffer, 0, sendBuffer, 0, bytesRead)
                        bytesRead
                    }
                    val alignedBytes = srcOffset and 1.inv()
                    if (srcOffset > alignedBytes) {
                        carryByte = sendBuffer[alignedBytes]
                        hasCarryByte = true
                    }
                    if (alignedBytes == 0) continue
                    val samplesInChunk = alignedBytes / BYTES_PER_MONO_16BIT_SAMPLE
                    val capturePtsUs = computeCapturePtsUs(
                        record = record,
                        audioTimestamp = audioTimestamp,
                        chunkStartSample = totalSamplesRead,
                        sampleRate = sampleRate,
                        lastPtsUs = lastPtsUs,
                    )
                    totalSamplesRead += samplesInChunk
                    lastPtsUs = capturePtsUs
                    try {
                        Framing.writeAudioPacket(
                            output = connection.output,
                            flags = AudioFlags.NONE,
                            channels = MONO_CHANNELS,
                            ptsUs = capturePtsUs,
                            pcmPayload = sendBuffer,
                            payloadOffset = 0,
                            payloadLength = alignedBytes,
                            packetBuffer = packetBuffer,
                            flush = true,
                        )
                    } catch (e: IOException) {
                        Log.i(TAG, "Audio socket write ended: ${e.message}")
                        break
                    }
                } else if (bytesRead < 0) {
                    Log.w(TAG, "AudioRecord read returned error code: $bytesRead")
                    break
                }
            }
        } catch (t: Throwable) {
            Log.w(TAG, "Audio recording loop error: ${t.javaClass.simpleName}: ${t.message}")
        } finally {
            runCatching {
                audioRecord?.stop()
                audioRecord?.release()
            }
            runCatching {
                connection.close()
            }
            var notifyRateCleared = false
            synchronized(stateLock) {
                if (sessionGeneration.get() == generation) {
                    activeRecord = null
                    activeConnection = null
                    if (activeSampleRate != null) {
                        activeSampleRate = null
                        notifyRateCleared = true
                    }
                    running.set(false)
                    if (workerThread === Thread.currentThread()) {
                        workerThread = null
                    }
                }
            }
            if (notifyRateCleared) {
                runCatching { onSampleRateChanged?.invoke(null) }
            }
            Log.i(TAG, "Audio channel closed and resources released")
        }
    }

    companion object {
        private const val TAG = "AudioStreamer"
        /** 2048 bytes = 1024 16-bit mono samples = ~21.3 ms of audio at 48kHz. */
        private const val CHUNK_SIZE = 2048
        private const val MONO_CHANNELS = 1
        private const val BYTES_PER_MONO_16BIT_SAMPLE = 2

        internal fun computeMonotonicPtsUs(
            rawPtsUs: Long,
            lastPtsUs: Long,
        ): Long = if (rawPtsUs > lastPtsUs) rawPtsUs else lastPtsUs + 1L

        private fun computeCapturePtsUs(
            record: AudioRecord,
            audioTimestamp: AudioTimestamp,
            chunkStartSample: Long,
            sampleRate: Int,
            lastPtsUs: Long,
        ): Long {
            val rawPtsUs = if (
                record.getTimestamp(audioTimestamp, AudioTimestamp.TIMEBASE_MONOTONIC) == AudioRecord.SUCCESS &&
                audioTimestamp.nanoTime > 0L
            ) {
                val deltaSamples = chunkStartSample - audioTimestamp.framePosition
                val deltaUs = (deltaSamples * 1_000_000L) / sampleRate
                (audioTimestamp.nanoTime / 1_000L + deltaUs).coerceAtLeast(0L)
            } else {
                System.nanoTime() / 1_000L
            }
            return computeMonotonicPtsUs(rawPtsUs, lastPtsUs)
        }
    }
}
