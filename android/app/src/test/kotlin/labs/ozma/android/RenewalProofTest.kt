package labs.ozma.android

import labs.ozma.android.crypto.Pkcs10Csr
import labs.ozma.android.crypto.RenewalProof
import labs.ozma.android.network.MobileEnrollmentClient
import labs.ozma.android.network.RenewalProofBody
import labs.ozma.android.network.RenewalRequest
import org.bouncycastle.operator.jcajce.JcaContentVerifierProviderBuilder
import org.bouncycastle.pkcs.PKCS10CertificationRequest
import org.json.JSONObject
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.File
import java.security.KeyFactory
import java.security.KeyPairGenerator
import java.security.Signature
import java.security.spec.ECGenParameterSpec
import java.security.spec.X509EncodedKeySpec
import java.util.Base64

class RenewalProofTest {

    /**
     * Canonical fixture shared with `controller/mobile_enrollment.py` and
     * `tests/unit/test_crypto_vectors.py`: field order, decimal integers, and
     * the trailing newline are all part of the signed contract.
     */
    private val fixture: JSONObject by lazy { loadFixture() }
    private val fields: JSONObject get() = fixture.getJSONObject("fields")
    private val fixedPayload: String get() = fixture.getString("payload_utf8")
    private val fixedControllerSpkiBase64: String
        get() = fixture.getString("signer_spki_der_b64")
    private val fixedControllerSignatureBase64: String
        get() = fixture.getString("signature_der_b64")

    private fun loadFixture(): JSONObject {
        val candidates = buildList {
            System.getProperty("ozma.crypto.fixtures")?.let { add(File(it)) }
            add(File("../../tests/fixtures/crypto"))
            add(File("../tests/fixtures/crypto"))
            add(File("tests/fixtures/crypto"))
        }
        val file = candidates
            .asSequence()
            .map { File(it, "mobile-renew-proof-v1.json") }
            .firstOrNull { it.isFile }
            ?: error("mobile-renew-proof-v1.json not found; set -Dozma.crypto.fixtures")
        return JSONObject(file.readText(Charsets.UTF_8))
    }

    @Test
    fun canonicalPayloadMatchesControllerByteForByte() {
        val actual = RenewalProof.buildPayload(
            oldCertSha256 = fields.getString("old_cert_sha256"),
            newSpkiSha256 = fields.getString("new_spki_sha256"),
            userId = fields.getString("user_id"),
            deviceId = fields.getString("device_id"),
            timestamp = fields.getLong("timestamp"),
            expiresAt = fields.getLong("expires_at"),
        )
        assertArrayEquals(fixedPayload.toByteArray(Charsets.UTF_8), actual)
        assertEquals(fixedPayload, actual.toString(Charsets.UTF_8))
        assertEquals(fixture.getString("payload_hex"), actual.toHex())
        assertEquals(fixture.getString("payload_sha256"), RenewalProof.sha256Hex(actual))
    }

    private fun ByteArray.toHex(): String =
        joinToString("") { (it.toInt() and 0xff).toString(16).padStart(2, '0') }

    @Test
    fun controllerSignedProofVerifiesWithFixedPublicKey() {
        val publicKey = KeyFactory.getInstance("EC").generatePublic(
            X509EncodedKeySpec(Base64.getDecoder().decode(fixedControllerSpkiBase64)),
        )
        val signature = Signature.getInstance("SHA256withECDSA").apply {
            initVerify(publicKey)
            update(fixedPayload.toByteArray(Charsets.UTF_8))
        }
        assertTrue(
            signature.verify(Base64.getDecoder().decode(fixedControllerSignatureBase64)),
        )
    }

    @Test
    fun commonNameSplitsOnFirstColon() {
        val identity = RenewalProof.parseIdentityCommonName("user-1:device-1")
        assertEquals("user-1", identity.userId)
        assertEquals("device-1", identity.deviceId)
        assertEquals("user-1:device-1", identity.commonName)
    }

    @Test(expected = IllegalStateException::class)
    fun commonNameWithoutDeviceIsRejected() {
        RenewalProof.parseIdentityCommonName("user-1")
    }

    @Test
    fun generatedCsrParsesAndVerifies() {
        val generator = KeyPairGenerator.getInstance("EC").apply {
            initialize(ECGenParameterSpec("secp256r1"))
        }
        val keyPair = generator.generateKeyPair()

        val der = Pkcs10Csr.generateDer(
            publicKey = keyPair.public,
            subjectCommonName = "user-1:device-1",
            signer = keyPair.private,
        )
        val csr = PKCS10CertificationRequest(der)
        assertEquals("CN=user-1:device-1", csr.subject.toString())
        assertTrue(
            csr.isSignatureValid(
                JcaContentVerifierProviderBuilder().build(keyPair.public),
            ),
        )
        assertTrue(csr.subjectPublicKeyInfo.encoded.isNotEmpty())
    }

    @Test
    fun generatedCsrPemIsAcceptedByControllerStyleParser() {
        val generator = KeyPairGenerator.getInstance("EC").apply {
            initialize(ECGenParameterSpec("secp256r1"))
        }
        val keyPair = generator.generateKeyPair()
        val pem = Pkcs10Csr.generatePem(keyPair.public, "user-1:device-1", keyPair.private)

        assertTrue(pem.startsWith("-----BEGIN CERTIFICATE REQUEST-----\n"))
        assertTrue(pem.endsWith("-----END CERTIFICATE REQUEST-----\n"))
        val body = pem
            .replace("-----BEGIN CERTIFICATE REQUEST-----", "")
            .replace("-----END CERTIFICATE REQUEST-----", "")
        val csr = PKCS10CertificationRequest(Base64.getMimeDecoder().decode(body))
        assertTrue(
            csr.isSignatureValid(
                JcaContentVerifierProviderBuilder().build(keyPair.public),
            ),
        )
        assertFalse(csr.subject.toString().isBlank())
    }

    @Test
    fun renewalRequestBodyUsesControllerFieldNames() {
        val body = MobileEnrollmentClient("https://controller.example").buildRenewalBody(
            RenewalRequest(
                csrPem = "-----BEGIN CERTIFICATE REQUEST-----\n...\n-----END CERTIFICATE REQUEST-----\n",
                proof = RenewalProofBody(
                    signatureBase64 = fixedControllerSignatureBase64,
                    timestamp = 1_700_000_000L,
                    expiresAt = 1_700_000_300L,
                ),
                deviceId = "device-1",
            ),
        )

        assertTrue(body.has("csr_pem"))
        assertEquals("device-1", body.getString("device_id"))
        val proof = body.getJSONObject("renew_proof")
        assertEquals(fixedControllerSignatureBase64, proof.getString("signature"))
        assertEquals(1_700_000_000L, proof.getLong("timestamp"))
        assertEquals(1_700_000_300L, proof.getLong("expires_at"))
        assertFalse(proof.has("expires"))
        assertFalse(body.has("mtls_public_key"))
    }
}
