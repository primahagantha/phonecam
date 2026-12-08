package com.phonecam.camera.transport

import com.phonecam.camera.protocol.toHex
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test
import java.math.BigInteger
import java.security.MessageDigest
import java.security.Principal
import java.security.PublicKey
import java.security.cert.CertificateException
import java.security.cert.X509Certificate
import java.util.Date
import javax.security.auth.x500.X500Principal

class TlsPinningTest {

    private class FakeCert(private val derBytes: ByteArray) : X509Certificate() {
        override fun getEncoded(): ByteArray = derBytes
        override fun checkValidity() = Unit
        override fun checkValidity(date: Date?) = Unit
        override fun getVersion(): Int = 3
        override fun getSerialNumber(): BigInteger = BigInteger.ONE
        override fun getIssuerDN(): Principal = X500Principal("CN=PhoneCam")
        override fun getSubjectDN(): Principal = X500Principal("CN=PhoneCam")
        override fun getNotBefore(): Date = Date(0)
        override fun getNotAfter(): Date = Date(Long.MAX_VALUE)
        override fun getTBSCertificate(): ByteArray = derBytes
        override fun getSignature(): ByteArray = ByteArray(0)
        override fun getSigAlgName(): String = "SHA256withECDSA"
        override fun getSigAlgOID(): String = "1.2.840.10045.4.3.2"
        override fun getSigAlgParams(): ByteArray? = null
        override fun getIssuerUniqueID(): BooleanArray? = null
        override fun getSubjectUniqueID(): BooleanArray? = null
        override fun getKeyUsage(): BooleanArray? = null
        override fun getBasicConstraints(): Int = -1
        override fun verify(key: PublicKey?) = Unit
        override fun verify(key: PublicKey?, sigProvider: String?) = Unit
        override fun toString(): String = "FakeCert"
        override fun getPublicKey(): PublicKey = object : PublicKey {
            override fun getAlgorithm(): String = "EC"
            override fun getFormat(): String = "X.509"
            override fun getEncoded(): ByteArray = ByteArray(0)
        }
        override fun hasUnsupportedCriticalExtension(): Boolean = false
        override fun getCriticalExtensionOIDs(): MutableSet<String>? = null
        override fun getNonCriticalExtensionOIDs(): MutableSet<String>? = null
        override fun getExtensionValue(oid: String?): ByteArray? = null
    }

    @Test
    fun `PinningTrustManager accepts matching SHA-256 fingerprint and rejects mismatches`() {
        val der = "mock-der-cert-bytes-v1.6.0".toByteArray(Charsets.UTF_8)
        val fp = MessageDigest.getInstance("SHA-256").digest(der).toHex()
        val cert = FakeCert(der)

        val matchingTm = PinningTrustManager(fp)
        matchingTm.checkServerTrusted(arrayOf(cert), "ECDHE_ECDSA")
        assertEquals(fp, matchingTm.peerCertSha256)

        val mismatchTm = PinningTrustManager("00".repeat(32))
        try {
            mismatchTm.checkServerTrusted(arrayOf(cert), "ECDHE_ECDSA")
            fail("expected CertificateException for mismatched fingerprint")
        } catch (_: CertificateException) {
            // expected
        }

        try {
            matchingTm.checkServerTrusted(emptyArray(), "ECDHE_ECDSA")
            fail("expected CertificateException for empty certificate chain")
        } catch (_: CertificateException) {
            // expected
        }
    }

    @Test
    fun `PinningTrustManager in TOFU mode records leaf cert SHA-256`() {
        val der = "loopback-tofu-cert".toByteArray(Charsets.UTF_8)
        val fp = MessageDigest.getInstance("SHA-256").digest(der).toHex()
        val tm = PinningTrustManager(expectedSha256Hex = null)
        tm.checkServerTrusted(arrayOf(FakeCert(der)), "ECDHE_ECDSA")
        assertEquals(fp, tm.peerCertSha256)
    }

    @Test
    fun `resolveExpectedCertPin requires pin on LAN and permits TOFU only on loopback`() {
        val explicit = "aa".repeat(32)
        val stored = "bb".repeat(32)

        assertEquals(
            CertPinPolicy.Pinned(explicit),
            PeerConnection.resolveExpectedCertPin("192.168.1.50", explicit, stored),
        )
        assertEquals(
            CertPinPolicy.Pinned(stored),
            PeerConnection.resolveExpectedCertPin("192.168.1.50", null, stored),
        )
        assertEquals(
            CertPinPolicy.LoopbackTofu,
            PeerConnection.resolveExpectedCertPin("127.0.0.1", null, null),
        )
        assertEquals(
            CertPinPolicy.LoopbackTofu,
            PeerConnection.resolveExpectedCertPin("::1", null, null),
        )
        assertTrue(
            PeerConnection.resolveExpectedCertPin("192.168.1.50", null, null) is CertPinPolicy.Rejected,
        )
        assertTrue(
            PeerConnection.resolveExpectedCertPin("127.0.0.1", "invalid-hex", null) is CertPinPolicy.Rejected,
        )
    }
}
