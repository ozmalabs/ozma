package labs.ozma.android

import labs.ozma.android.crypto.Pkcs10Csr
import labs.ozma.android.crypto.RenewalProof
import labs.ozma.android.network.MobileEnrollmentClient
import labs.ozma.android.network.RenewalProofBody
import labs.ozma.android.network.RenewalRequest
import org.bouncycastle.operator.jcajce.JcaContentVerifierProviderBuilder
import org.bouncycastle.pkcs.PKCS10CertificationRequest
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import java.security.KeyFactory
import java.security.KeyPairGenerator
import java.security.Signature
import java.security.spec.ECGenParameterSpec
import java.security.spec.X509EncodedKeySpec
import java.util.Base64

class RenewalProofTest {

    /**
     * Produced by the controller helper `build_renew_proof_payload` with the
     * same logical inputs. Field order, decimal integers, and trailing newline
     * are all part of the contract.
     */
    private val fixedPayload =
        "ozma-mobile-renew-proof-v1\n" +
            "old_cert_sha256=" + "ab".repeat(32) + "\n" +
            "new_spki_sha256=2a22a91fd74ac9b9f4b2c1fb92f110969b008d8a304e13442cacfa1599d21069\n" +
            "user_id=user-1\n" +
            "device_id=device-1\n" +
            "timestamp=1700000000\n" +
            "expires_at=1700000300\n"

    private val fixedControllerSpkiBase64 =
        "MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEn62Erq4Iu+9/AQAU2CzvagneKwz4cbXODE8dE6WaWTQHy0V2nxBw4sJHD+Wxv+YxM8CwzcZOpL83kajsKgf9Tw=="

    private val fixedControllerSignatureBase64 =
        "MEQCIDGkRmDC+LuLp1UJ75/1iFpoSgJK5bXw7PeD4iRZPghwAiBKkneX66zDo1XOJ1AD4xuslveGeCxfMRl2XHYrMfhkvw=="

    @Test
    fun canonicalPayloadMatchesControllerByteForByte() {
        val actual = RenewalProof.buildPayload(
            oldCertSha256 = "ab".repeat(32),
            newSpkiSha256 = "2a22a91fd74ac9b9f4b2c1fb92f110969b008d8a304e13442cacfa1599d21069",
            userId = "user-1",
            deviceId = "device-1",
            timestamp = 1_700_000_000L,
            expiresAt = 1_700_000_300L,
        )
        assertArrayEquals(fixedPayload.toByteArray(Charsets.UTF_8), actual)
        assertEquals(fixedPayload, actual.toString(Charsets.UTF_8))
    }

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
