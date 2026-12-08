package com.phonecam.camera.transport

import android.util.Log
import com.phonecam.camera.data.IdentityStore
import com.phonecam.camera.protocol.Auth
import com.phonecam.camera.protocol.AuthMode
import com.phonecam.camera.protocol.ChannelRole
import com.phonecam.camera.protocol.Framing
import com.phonecam.camera.protocol.HandshakeStatus
import com.phonecam.camera.protocol.Proto
import com.phonecam.camera.protocol.ServerResponse
import com.phonecam.camera.protocol.toHex
import kotlinx.serialization.json.JsonPrimitive
import java.io.BufferedInputStream
import java.io.BufferedOutputStream
import java.io.DataInputStream
import java.io.DataOutputStream
import java.io.IOException
import java.net.InetSocketAddress
import java.net.Socket
import java.net.SocketTimeoutException
import java.security.MessageDigest
import java.security.SecureRandom
import java.security.cert.CertificateException
import java.security.cert.X509Certificate
import javax.net.ssl.SSLContext
import javax.net.ssl.SSLException
import javax.net.ssl.SSLSocket
import javax.net.ssl.TrustManager
import javax.net.ssl.X509TrustManager

/**
 * The outcome of a dial attempt, expressed in terms the UI can show (PRD §38).
 *
 * Every variant maps to human copy; the UI never renders a raw exception, and an
 * expected condition is never presented as a modal error (§39).
 */
sealed class DialResult {
    /** Handshake accepted; [connection] is ready for framed traffic. */
    data class Ok(val connection: PeerConnection) : DialResult()

    /**
     * A `pairRequest` reached the desktop and a human prompt is now showing.
     * The connection stays open so the decision can arrive over it (§4.3).
     */
    data class ApprovalPending(val connection: PeerConnection) : DialResult()

    /** The desktop declined: bad token, bad HMAC, or a replayed nonce. */
    data object Denied : DialResult()

    /**
     * The PC does not recognise this phone's stored credentials.
     *
     * Distinct from [Denied] because the remedy is different: nothing was
     * declined, the PC simply has no record of this device, so the phone has to
     * pair again rather than wait for an approval that will never come.
     */
    data object CredentialsRejected : DialResult()

    data object VersionMismatch : DialResult()

    data object Busy : DialResult()

    data object TokenExpired : DialResult()

    data object BadRequest : DialResult()

    data object UnauthorizedSource : DialResult()

    data class Unreachable(val message: String) : DialResult()

    data class Failed(val message: String) : DialResult()
}

/**
 * Maps the desktop's handshake status to the outcome the session acts on.
 *
 * Kept pure and socket-free — [connection] is only evaluated for the two
 * outcomes that keep the channel — so the decision that says "pair again" or
 * "here is an error" is unit-testable. The mapping is where the phone's recovery
 * from a PC that no longer knows it was silently broken, and a live dial is not
 * available to a unit test, but the decision that was wrong is.
 *
 * The subtle case is [HandshakeStatus.DENIED]. A human *denial* never arrives as
 * this status: the desktop answers a pair request with
 * [HandshakeStatus.APPROVAL_PENDING] and then pushes the user's decision down
 * that same socket as a `pair_denied` control message, after which it closes the
 * socket instead of promoting it to the control channel
 * (`CoreSession::HandlePhoneConnection`, `native/core/src/core_session.cpp`). So
 * on a device-secret dial `denied` cannot mean "a person said no" — the core
 * sends it only when it has no record of the device, when the HMAC does not
 * match, or when the nonce replays (`CoreSession::Authenticate`). Each of those
 * means the stored secret is no longer usable, and pairing again is the way out,
 * so a device-secret `denied` becomes [DialResult.CredentialsRejected]. A
 * pairing-token dial is different: the token is a freshly scanned QR code rather
 * than a stale secret, `denied` there is a genuine refusal, so it stays
 * [DialResult.Denied].
 *
 * [HandshakeStatus.TOKEN_EXPIRED] maps to [DialResult.TokenExpired] on pairing-token
 * dials so the expired-QR message is reachable, and [DialResult.CredentialsRejected]
 * on device-secret dials so stale credentials trigger silent re-pairing.
 */
fun dialResultFor(
    status: HandshakeStatus,
    authMode: AuthMode,
    connection: () -> PeerConnection,
): DialResult = when (status) {
    HandshakeStatus.OK -> DialResult.Ok(connection())
    HandshakeStatus.APPROVAL_PENDING -> DialResult.ApprovalPending(connection())
    HandshakeStatus.DENIED ->
        if (authMode == AuthMode.DEVICE_SECRET) DialResult.CredentialsRejected else DialResult.Denied
    HandshakeStatus.VERSION_MISMATCH -> DialResult.VersionMismatch
    HandshakeStatus.BUSY -> DialResult.Busy
    HandshakeStatus.TOKEN_EXPIRED ->
        if (authMode == AuthMode.PAIRING_TOKEN) DialResult.TokenExpired else DialResult.CredentialsRejected
    HandshakeStatus.BAD_REQUEST -> DialResult.BadRequest
    HandshakeStatus.UNAUTHORIZED_SOURCE -> DialResult.UnauthorizedSource
}

/** Policy for validating the desktop's TLS 1.3 certificate fingerprint. */
internal sealed class CertPinPolicy {
    data class Pinned(val sha256Hex: String) : CertPinPolicy()
    data object LoopbackTofu : CertPinPolicy()
    data class Rejected(val reason: String) : CertPinPolicy()
}

/**
 * Custom [X509TrustManager] enforcing SHA-256 certificate pinning (64 lowercase hex
 * chars of DER-encoded leaf cert) over TLS 1.3, skipping hostname verification
 * because LAN IPs vary and USB ADB uses `127.0.0.1`.
 */
internal class PinningTrustManager(
    private val expectedSha256Hex: String?,
) : X509TrustManager {
    @Volatile
    var peerCertSha256: String? = null
        private set

    override fun checkClientTrusted(chain: Array<out X509Certificate>?, authType: String?) {
        throw CertificateException("Client authentication is not supported")
    }

    override fun checkServerTrusted(chain: Array<out X509Certificate>?, authType: String?) {
        if (chain.isNullOrEmpty()) {
            throw CertificateException("Desktop presented no TLS certificate")
        }
        val der = chain[0].encoded
            ?: throw CertificateException("Desktop TLS certificate has no DER encoding")
        val actual = MessageDigest.getInstance("SHA-256").digest(der).toHex()
        peerCertSha256 = actual

        val expected = expectedSha256Hex ?: return
        val expectedBytes = expected.toByteArray(Charsets.US_ASCII)
        val actualBytes = actual.toByteArray(Charsets.US_ASCII)
        if (!MessageDigest.isEqual(expectedBytes, actualBytes)) {
            throw CertificateException("Desktop TLS certificate fingerprint mismatch")
        }
    }

    override fun getAcceptedIssuers(): Array<X509Certificate> = emptyArray()
}

/** A dialled, handshake-completed TLS 1.3 connection with framed readers/writers. */
class PeerConnection(
    val socket: Socket,
    val input: DataInputStream,
    val output: DataOutputStream,
    val role: ChannelRole,
    val response: ServerResponse,
    val peerCertSha256: String? = null,
) : AutoCloseable {

    @Volatile
    private var closed = false

    override fun close() {
        if (closed) return
        closed = true
        runCatching { socket.close() }
    }

    val isOpen: Boolean
        get() = !closed && socket.isConnected && !socket.isClosed

    companion object {
        private const val TAG = "PeerConnection"
        private const val TLS_PROTOCOL = "TLSv1.3"
        private const val SOCKET_BUFFER = 256 * 1024
        private const val VIDEO_SOCKET_SEND_BUFFER = 128 * 1024
        private const val CONNECT_TIMEOUT_MS = 4000
        private const val HANDSHAKE_TIMEOUT_MS = 8000

        internal fun isLoopbackHost(host: String): Boolean {
            val normalized = host.trim().lowercase()
            return normalized == "127.0.0.1" || normalized == "localhost" || normalized == "::1"
        }

        internal fun resolveExpectedCertPin(
            host: String,
            explicitPin: String?,
            storedPin: String?,
        ): CertPinPolicy {
            if (explicitPin != null && IdentityStore.normalizeSha256Hex(explicitPin) == null) {
                return CertPinPolicy.Rejected("Invalid desktop TLS certificate fingerprint.")
            }
            val pin = IdentityStore.normalizeSha256Hex(explicitPin)
                ?: IdentityStore.normalizeSha256Hex(storedPin)
            if (pin != null) {
                return CertPinPolicy.Pinned(pin)
            }
            if (isLoopbackHost(host)) {
                return CertPinPolicy.LoopbackTofu
            }
            return CertPinPolicy.Rejected(
                "Missing desktop TLS certificate fingerprint. Pair via QR code or network discovery.",
            )
        }

        /**
         * Dials the desktop over TLS 1.3 and completes the handshake.
         *
         * The phone is always the TCP/TLS client (docs/protocol.md §1). Several
         * credentials sign the desktop's fresh nonce, so [buildAuth] receives the
         * greeting's nonce rather than the caller passing a finished string.
         */
        fun dial(
            host: String,
            port: Int,
            role: ChannelRole,
            authMode: AuthMode,
            clientNonce: Long,
            expectedCertSha256: String? = null,
            storedCertSha256: String? = null,
            buildAuth: (serverNonce: ByteArray) -> String = { "" },
            connectTimeoutMs: Int = CONNECT_TIMEOUT_MS,
            handshakeTimeoutMs: Int = HANDSHAKE_TIMEOUT_MS,
        ): DialResult {
            val pinPolicy = resolveExpectedCertPin(host, expectedCertSha256, storedCertSha256)
            if (pinPolicy is CertPinPolicy.Rejected) {
                return DialResult.Failed(pinPolicy.reason)
            }
            val pinnedFingerprint = (pinPolicy as? CertPinPolicy.Pinned)?.sha256Hex

            val rawSocket = Socket()
            var activeSocket: Socket = rawSocket
            return try {
                rawSocket.tcpNoDelay = true
                if (role == ChannelRole.VIDEO) {
                    // Keep kernel TCP send buffer bounded so stale H.264 frames never pile up
                    // into hundreds of milliseconds of bufferbloat on congested Wi-Fi links.
                    runCatching { rawSocket.sendBufferSize = VIDEO_SOCKET_SEND_BUFFER }
                }
                rawSocket.connect(InetSocketAddress(host, port), connectTimeoutMs)
                rawSocket.soTimeout = handshakeTimeoutMs

                val trustManager = PinningTrustManager(pinnedFingerprint)
                val sslContext = SSLContext.getInstance("TLS").apply {
                    init(null, arrayOf<TrustManager>(trustManager), SecureRandom())
                }
                val sslSocket = (sslContext.socketFactory.createSocket(rawSocket, host, port, true) as SSLSocket).apply {
                    if (!supportedProtocols.contains(TLS_PROTOCOL)) {
                        throw IOException("TLS 1.3 is required but not supported on this device")
                    }
                    enabledProtocols = arrayOf(TLS_PROTOCOL)
                    useClientMode = true
                    sslParameters = sslParameters.apply {
                        endpointIdentificationAlgorithm = null
                    }
                }
                activeSocket = sslSocket
                sslSocket.startHandshake()
                if (sslSocket.session.protocol != TLS_PROTOCOL) {
                    throw SSLException("Unexpected TLS protocol negotiated: ${sslSocket.session.protocol}")
                }

                val outBufSize = if (role == ChannelRole.VIDEO) VIDEO_SOCKET_SEND_BUFFER else SOCKET_BUFFER
                val input = DataInputStream(BufferedInputStream(sslSocket.getInputStream(), SOCKET_BUFFER))
                val output = DataOutputStream(BufferedOutputStream(sslSocket.getOutputStream(), outBufSize))

                val greeting = Framing.readGreeting(input)
                if (greeting.protoVersion != Proto.VERSION) {
                    sslSocket.close()
                    return DialResult.VersionMismatch
                }
                if (greeting.status != HandshakeStatus.OK) {
                    sslSocket.close()
                    return when (greeting.status) {
                        HandshakeStatus.BUSY -> DialResult.Busy
                        HandshakeStatus.VERSION_MISMATCH -> DialResult.VersionMismatch
                        else -> DialResult.Failed("The PC refused the connection.")
                    }
                }

                Framing.writeHandshake(output, role, authMode, clientNonce, buildAuth(greeting.serverNonce))
                val response = Framing.readResponse(input)

                val peerCert = trustManager.peerCertSha256
                val responseCert = response.json?.get("tlsCertSha256")
                    ?.let { (it as? JsonPrimitive)?.content }
                    ?.let { IdentityStore.normalizeSha256Hex(it) }
                if (responseCert != null && peerCert != null && responseCert != peerCert) {
                    sslSocket.close()
                    return DialResult.Failed("Desktop TLS certificate fingerprint mismatch.")
                }

                // Past the handshake the channel is long-lived and must not time
                // out while the phone waits idle for a control command.
                sslSocket.soTimeout = 0

                val connection = PeerConnection(
                    socket = sslSocket,
                    input = input,
                    output = output,
                    role = role,
                    response = response,
                    peerCertSha256 = peerCert ?: pinnedFingerprint,
                )
                val mapped = dialResultFor(response.status, authMode) { connection }
                // Only the two outcomes that keep the channel may hold the
                // socket; every refusal is closed before it is reported.
                if (mapped !is DialResult.Ok && mapped !is DialResult.ApprovalPending) {
                    connection.close()
                }
                mapped
            } catch (timeout: SocketTimeoutException) {
                runCatching { activeSocket.close() }
                DialResult.Unreachable("The PC didn't respond. Check that PhoneCam Desktop is running.")
            } catch (ssl: SSLException) {
                runCatching { activeSocket.close() }
                Log.w(TAG, "TLS handshake to $host:$port failed: ${ssl.javaClass.simpleName}: ${ssl.message}")
                DialResult.Failed("Couldn't verify the PC's TLS certificate. Scan a fresh QR code and try again.")
            } catch (io: IOException) {
                runCatching { activeSocket.close() }
                Log.w(TAG, "dial to $host:$port failed: ${io.javaClass.simpleName}")
                DialResult.Unreachable(
                    "Couldn't reach $host:$port. Check the address and that both devices are on the same network.",
                )
            } catch (t: Throwable) {
                runCatching { activeSocket.close() }
                Log.w(TAG, "dial to $host:$port threw ${t.javaClass.simpleName}")
                DialResult.Failed("Connection failed: ${t.javaClass.simpleName}")
            }
        }

        /**
         * Dials the video or audio channel as a device the desktop already knows.
         *
         * `StreamSession` calls this to open `role = 2` (or `AudioStreamer` for `role = 3`).
         * It is [dialWithTokenOrSecret] without the token branch, and it is kept as a separate
         * name because secondary channels are never where pairing starts (docs/protocol.md §4.2).
         */
        fun dialAsKnownDevice(
            identity: IdentityStore,
            host: String,
            port: Int,
            role: ChannelRole,
            expectedCertSha256: String? = null,
        ): DialResult = dialWithTokenOrSecret(
            identity = identity,
            host = host,
            port = port,
            role = role,
            token = null,
            expectedCertSha256 = expectedCertSha256,
        )

        /**
         * Dials with either a scanned pairing token or the stored device secret.
         *
         * This is the single entry point the session uses for the control channel:
         * QR pairing when a token is present, silent re-authentication when the
         * phone already holds a secret, and a desktop approval prompt otherwise
         * (docs §4.2, §4.3, §4.4).
         */
        fun dialWithTokenOrSecret(
            identity: IdentityStore,
            host: String,
            port: Int,
            role: ChannelRole,
            token: String? = null,
            expectedCertSha256: String? = null,
        ): DialResult {
            val clientNonce = identity.nextClientNonce()
            val storedPin = identity.pairedTlsCertSha256

            if (token != null) {
                return dial(
                    host = host,
                    port = port,
                    role = role,
                    authMode = AuthMode.PAIRING_TOKEN,
                    clientNonce = clientNonce,
                    expectedCertSha256 = expectedCertSha256,
                    storedCertSha256 = storedPin,
                    buildAuth = { token },
                )
            }

            val secret = identity.deviceSecretHex
            return if (secret != null) {
                dial(
                    host = host,
                    port = port,
                    role = role,
                    authMode = AuthMode.DEVICE_SECRET,
                    clientNonce = clientNonce,
                    expectedCertSha256 = expectedCertSha256,
                    storedCertSha256 = storedPin,
                    buildAuth = { serverNonce ->
                        Auth.deviceSecretAuth(identity.deviceId, secret, serverNonce, clientNonce)
                    },
                )
            } else {
                dial(
                    host = host,
                    port = port,
                    role = role,
                    authMode = AuthMode.PAIR_REQUEST,
                    clientNonce = clientNonce,
                    expectedCertSha256 = expectedCertSha256,
                    storedCertSha256 = storedPin,
                    buildAuth = { serverNonce ->
                        Auth.pairRequestAuth(identity.deviceId, null, serverNonce, clientNonce)
                    },
                )
            }
        }
    }
}
