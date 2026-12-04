package labs.ozma.android

import labs.ozma.android.crypto.KeyBackingTier
import labs.ozma.android.crypto.Pkcs10Csr
import labs.ozma.android.network.EnrollmentErrorCode
import labs.ozma.android.network.EnrollmentRequest
import labs.ozma.android.network.EnrollmentResponseException
import labs.ozma.android.network.MobileEnrollmentClient
import org.bouncycastle.asn1.x500.X500Name
import org.bouncycastle.asn1.x509.BasicConstraints
import org.bouncycastle.asn1.x509.ExtendedKeyUsage
import org.bouncycastle.asn1.x509.Extension
import org.bouncycastle.asn1.x509.KeyPurposeId
import org.bouncycastle.asn1.x509.KeyUsage
import org.bouncycastle.cert.jcajce.JcaX509CertificateConverter
import org.bouncycastle.cert.jcajce.JcaX509v3CertificateBuilder
import org.bouncycastle.jce.provider.BouncyCastleProvider
import org.bouncycastle.operator.jcajce.JcaContentSignerBuilder
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import java.math.BigInteger
import java.security.KeyPair
import java.security.KeyPairGenerator
import java.security.PublicKey
import java.security.Security
import java.security.cert.X509Certificate
import java.security.spec.ECGenParameterSpec
import java.util.Base64
import java.util.Date

class EnrollmentResponseParsingTest {

    private val client = MobileEnrollmentClient("https://controller.example")

    private val pki: TestPki by lazy { createPki() }

    @Test
    fun newControllerPayloadParsesCertificateCaSerialAndExpiry() {
        val response = client.parseEnrollmentResponse(basePayload(), pki.leafKey.public)

        assertEquals("device-1", response.deviceId)
        assertEquals("10.202.0.2/32", response.assignedIpCidr)
        assertEquals(pki.leafPem.trim(), response.clientCertificatePem)
        assertEquals(pki.caPem.trim(), response.caCertificatePem)
        assertEquals(pki.leafCert.serialNumber.toString(16), response.certSerial)
        assertEquals(pki.leafCert.notAfter.time, response.expiresAtEpochMs)
        assertEquals("controller-wg-pub", response.controllerWgPublicKey)
        assertEquals("controller.example:51820", response.controllerWgEndpoint)
        assertEquals(listOf("10.202.0.0/16"), response.allowedIps)
    }

    @Test
    fun legacyPayloadFieldsAreAcceptedWhenNewFieldsAreAbsent() {
        val legacy = JSONObject(basePayload().toString()).apply {
            remove("mtls_certificate_pem")
            put("client_certificate_pem", pki.leafPem)
            remove("expires_at")
            put("expires_at_epoch_ms", pki.leafCert.notAfter.time)
            getJSONObject("wireguard").apply {
                remove("controller_public_key")
                put("public_key", "controller-wg-pub")
            }
        }

        val response = client.parseEnrollmentResponse(legacy, pki.leafKey.public)

        assertEquals(pki.leafPem.trim(), response.clientCertificatePem)
        assertEquals(pki.leafCert.notAfter.time, response.expiresAtEpochMs)
        assertEquals("controller-wg-pub", response.controllerWgPublicKey)
    }

    @Test
    fun rfc3339ExpiryIsConvertedToEpochMillis() {
        val payload = basePayload().put(
            "expires_at",
            pki.leafCert.notAfter.toInstant().toString(),
        )

        val response = client.parseEnrollmentResponse(payload, pki.leafKey.public)

        assertEquals(pki.leafCert.notAfter.time, response.expiresAtEpochMs)
    }

    @Test
    fun conflictingCurrentAndLegacyCertificateFieldsAreRejected() {
        val payload = basePayload().put("client_certificate_pem", pki.caPem)

        assertFailureCode(EnrollmentErrorCode.AMBIGUOUS_CERTIFICATE) {
            client.parseEnrollmentResponse(payload, pki.leafKey.public)
        }
    }

    @Test
    fun missingCertificateIsRejected() {
        val payload = basePayload().apply {
            remove("mtls_certificate_pem")
            remove("client_certificate_pem")
        }

        assertFailureCode(EnrollmentErrorCode.MISSING_CERTIFICATE) {
            client.parseEnrollmentResponse(payload, pki.leafKey.public)
        }
    }

    @Test
    fun missingCaCertificateIsRejected() {
        val payload = basePayload().apply { remove("ca_certificate_pem") }

        assertFailureCode(EnrollmentErrorCode.MISSING_CA_CERTIFICATE) {
            client.parseEnrollmentResponse(payload, pki.leafKey.public)
        }
    }

    @Test
    fun nonCaCertificateInCaFieldIsRejected() {
        val payload = basePayload().put("ca_certificate_pem", pki.leafPem)

        assertFailureCode(EnrollmentErrorCode.INVALID_CA_CERTIFICATE) {
            client.parseEnrollmentResponse(payload, pki.leafKey.public)
        }
    }

    @Test
    fun caThatDidNotSignLeafIsRejected() {
        val otherCa = createPki()
        val payload = basePayload().put("ca_certificate_pem", otherCa.caPem)

        assertFailureCode(EnrollmentErrorCode.CA_SIGNATURE_MISMATCH) {
            client.parseEnrollmentResponse(payload, pki.leafKey.public)
        }
    }

    @Test
    fun invalidExpiryIsRejected() {
        val payload = basePayload().put("expires_at", "not-a-timestamp")

        assertFailureCode(EnrollmentErrorCode.INVALID_EXPIRY) {
            client.parseEnrollmentResponse(payload, pki.leafKey.public)
        }
    }

    @Test
    fun expiryThatDisagreesWithCertificateIsRejected() {
        val payload = basePayload().put(
            "expires_at",
            (pki.leafCert.notAfter.time / 1000L) + 86_400L,
        )

        assertFailureCode(EnrollmentErrorCode.EXPIRY_MISMATCH) {
            client.parseEnrollmentResponse(payload, pki.leafKey.public)
        }
    }

    @Test
    fun certificateKeyMismatchIsRejected() {
        val otherKey = generateKeyPair().public

        assertFailureCode(EnrollmentErrorCode.CERT_KEY_MISMATCH) {
            client.parseEnrollmentResponse(basePayload(), otherKey)
        }
    }

    @Test
    fun certificateSerialMismatchIsRejected() {
        val payload = basePayload().put("cert_serial", "deadbeef")

        assertFailureCode(EnrollmentErrorCode.CERT_SERIAL_MISMATCH) {
            client.parseEnrollmentResponse(payload, pki.leafKey.public)
        }
    }

    @Test
    fun malformedCertificateSerialIsRejected() {
        val payload = basePayload().put("cert_serial", "not-hex")

        assertFailureCode(EnrollmentErrorCode.INVALID_CERT_SERIAL) {
            client.parseEnrollmentResponse(payload, pki.leafKey.public)
        }
    }

    @Test
    fun renewalResponseIsCheckedAgainstTheCsrKey() {
        val csrPem = Pkcs10Csr.generatePem(
            publicKey = pki.leafKey.public,
            subjectCommonName = "user-1:device-1",
            signer = pki.leafKey.private,
        )
        val csrKey = Pkcs10Csr.publicKeyFromPem(csrPem)

        val response = client.parseRenewalResponse(basePayload(), csrKey)

        assertEquals(pki.leafPem.trim(), response.clientCertificatePem)
        assertEquals(pki.caPem.trim(), response.caCertificatePem)
        assertEquals(pki.leafCert.serialNumber.toString(16), response.certSerial)
        assertEquals(pki.leafCert.notAfter.time, response.expiresAtEpochMs)
    }

    @Test
    fun renewalResponseForDifferentCsrKeyIsRejected() {
        val otherKey = generateKeyPair()
        val csrPem = Pkcs10Csr.generatePem(
            publicKey = otherKey.public,
            subjectCommonName = "user-1:device-1",
            signer = otherKey.private,
        )

        assertFailureCode(EnrollmentErrorCode.CERT_KEY_MISMATCH) {
            client.parseRenewalResponse(basePayload(), Pkcs10Csr.publicKeyFromPem(csrPem))
        }
    }

    @Test
    fun enrollmentBodyUsesControllerFieldNames() {
        val requestKey = generateKeyPair()
        val request = EnrollmentRequest(
            token = "enroll-token",
            mtlsPublicKeyDerBase64 = Base64.getEncoder().encodeToString(requestKey.public.encoded),
            wireguardPublicKeyBase64 = "wg-pub",
            keyAttestationChainBase64 = listOf("attestation-der"),
            keyBackingTier = KeyBackingTier.TEE,
            integrityProvider = "play_integrity",
            integrityToken = "integrity-token",
            deviceName = "Pixel Test",
        )

        val body = client.buildEnrollmentBody(request)

        assertEquals("wg-pub", body.getString("wg_public_key"))
        assertTrue(body.getString("mtls_public_key_pem").startsWith("-----BEGIN PUBLIC KEY-----"))
        assertEquals("android", body.getString("platform"))
        assertEquals("integrity-token", body.getString("attestation_token"))
        assertFalse(body.has("wireguard_public_key"))
        assertFalse(body.has("mtls_public_key"))
    }

    private fun basePayload(): JSONObject = JSONObject()
        .put("device_id", "device-1")
        .put("assigned_ip", "10.202.0.2")
        .put("cert_serial", pki.leafCert.serialNumber.toString(16))
        .put("expires_at", pki.leafCert.notAfter.time / 1000.0)
        .put("mtls_certificate_pem", pki.leafPem)
        .put("ca_certificate_pem", pki.caPem)
        .put(
            "wireguard",
            JSONObject()
                .put("assigned_ip", "10.202.0.2/32")
                .put("controller_public_key", "controller-wg-pub")
                .put("endpoint", "controller.example:51820")
                .put("allowed_ips", JSONArray(listOf("10.202.0.0/16"))),
        )

    private fun assertFailureCode(expected: EnrollmentErrorCode, block: () -> Unit) {
        val error = assertThrows(EnrollmentResponseException::class.java) { block() }
        assertEquals(expected, error.code)
    }

    private fun createPki(): TestPki {
        val now = System.currentTimeMillis()
        val caKeys = generateKeyPair()
        val caName = X500Name("CN=Test Mobile Client CA")
        val caBuilder = JcaX509v3CertificateBuilder(
            caName,
            BigInteger.ONE,
            Date(now - 86_400_000L),
            Date(now + 365L * 86_400_000L),
            caName,
            caKeys.public,
        ).apply {
            addExtension(Extension.basicConstraints, true, BasicConstraints(true))
            addExtension(
                Extension.keyUsage,
                true,
                KeyUsage(KeyUsage.keyCertSign or KeyUsage.cRLSign),
            )
        }
        val caCert = sign(caBuilder, caKeys)
        val leafKeys = generateKeyPair()
        val serial = BigInteger("4f3c2b1a09", 16)
        val leafBuilder = JcaX509v3CertificateBuilder(
            caName,
            serial,
            Date(now - 60_000L),
            Date(now + 30L * 86_400_000L),
            X500Name("CN=user-1:device-1"),
            leafKeys.public,
        ).apply {
            addExtension(Extension.basicConstraints, true, BasicConstraints(false))
            addExtension(
                Extension.keyUsage,
                true,
                KeyUsage(KeyUsage.digitalSignature),
            )
            addExtension(
                Extension.extendedKeyUsage,
                false,
                ExtendedKeyUsage(KeyPurposeId.id_kp_clientAuth),
            )
        }
        val leafCert = sign(leafBuilder, caKeys)
        return TestPki(
            caCert = caCert,
            caPem = toPem(caCert),
            leafCert = leafCert,
            leafKey = leafKeys,
            leafPem = toPem(leafCert),
        )
    }

    private fun sign(
        builder: JcaX509v3CertificateBuilder,
        caKeys: KeyPair,
    ): X509Certificate {
        val signer = JcaContentSignerBuilder("SHA256withECDSA")
            .setProvider(BouncyCastleProvider.PROVIDER_NAME)
            .build(caKeys.private)
        return JcaX509CertificateConverter()
            .setProvider(BouncyCastleProvider.PROVIDER_NAME)
            .getCertificate(builder.build(signer))
    }

    private fun generateKeyPair(): KeyPair =
        KeyPairGenerator.getInstance("EC", BouncyCastleProvider.PROVIDER_NAME).apply {
            initialize(ECGenParameterSpec("secp256r1"))
        }.generateKeyPair()

    private fun toPem(certificate: X509Certificate): String {
        val body = Base64.getMimeEncoder(64, "\n".toByteArray())
            .encodeToString(certificate.encoded)
        return "-----BEGIN CERTIFICATE-----\n$body\n-----END CERTIFICATE-----\n"
    }

    private data class TestPki(
        val caCert: X509Certificate,
        val caPem: String,
        val leafCert: X509Certificate,
        val leafKey: KeyPair,
        val leafPem: String,
    )

    private companion object {
        init {
            if (Security.getProvider(BouncyCastleProvider.PROVIDER_NAME) == null) {
                Security.addProvider(BouncyCastleProvider())
            }
        }
    }
}
