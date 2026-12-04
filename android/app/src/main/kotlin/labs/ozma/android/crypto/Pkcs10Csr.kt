package labs.ozma.android.crypto

import java.security.PrivateKey
import java.security.PublicKey
import java.security.Signature
import java.util.Base64

/**
 * Minimal PKCS#10 CSR encoder for P-256 keys.
 *
 * Android's public JCA surface has no CSR builder. The controller only needs a
 * valid `CertificationRequest` with the new SubjectPublicKeyInfo and an
 * ecdsa-with-SHA256 signature, so this encoder emits the DER structure directly
 * rather than pulling a full ASN.1 dependency into the app.
 */
object Pkcs10Csr {

    private val ECDSA_WITH_SHA256 = byteArrayOf(
        0x30, 0x0a, // AlgorithmIdentifier SEQUENCE
        0x06, 0x08, // OID
        0x2a, 0x86.toByte(), 0x48, 0xce.toByte(), 0x3d, 0x04, 0x03, 0x02, // 1.2.840.10045.4.3.2
    )

    fun generatePem(
        publicKey: PublicKey,
        subjectCommonName: String,
        signer: PrivateKey,
    ): String = toPem(generateDer(publicKey, subjectCommonName, signer))

    fun generateDer(
        publicKey: PublicKey,
        subjectCommonName: String,
        signer: PrivateKey,
    ): ByteArray {
        require(publicKey.algorithm.equals("EC", ignoreCase = true)) {
            "certificate renewal requires an EC P-256 key, got ${publicKey.algorithm}"
        }
        val spki = requireNotNull(publicKey.encoded) { "public key has no X.509 encoding" }

        val requestInfo = der(
            0x30,
            derIntegerZero() +
                der(0x30, der(0x31, der(0x30, commonNameOid() + derUtf8String(subjectCommonName)))) +
                spki +
                byteArrayOf(0xa0.toByte(), 0x00), // empty attributes [0] IMPLICIT
        )

        val signature = Signature.getInstance("SHA256withECDSA").run {
            initSign(signer)
            update(requestInfo)
            sign()
        }

        return der(
            0x30,
            requestInfo + ECDSA_WITH_SHA256 + derBitString(signature),
        )
    }

    fun toPem(der: ByteArray): String {
        val base64 = Base64.getEncoder().encodeToString(der)
        return buildString {
            append("-----BEGIN CERTIFICATE REQUEST-----\n")
            base64.chunked(64).forEach {
                append(it)
                append('\n')
            }
            append("-----END CERTIFICATE REQUEST-----\n")
        }
    }

    private fun derIntegerZero(): ByteArray = byteArrayOf(0x02, 0x01, 0x00)

    private fun commonNameOid(): ByteArray =
        byteArrayOf(0x06, 0x03, 0x55, 0x04, 0x03) // 2.5.4.3

    private fun derUtf8String(value: String): ByteArray =
        der(0x0c, value.toByteArray(Charsets.UTF_8))

    private fun derBitString(value: ByteArray): ByteArray =
        der(0x03, byteArrayOf(0x00) + value)

    private fun der(tag: Int, content: ByteArray): ByteArray =
        byteArrayOf(tag.toByte()) + derLength(content.size) + content

    private fun derLength(length: Int): ByteArray = when {
        length < 0x80 -> byteArrayOf(length.toByte())
        length <= 0xff -> byteArrayOf(0x81.toByte(), length.toByte())
        length <= 0xffff -> byteArrayOf(
            0x82.toByte(),
            (length ushr 8).toByte(),
            length.toByte(),
        )
        else -> throw IllegalArgumentException("DER value too long: $length")
    }
}
