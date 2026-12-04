package labs.ozma.android.crypto

import java.security.KeyFactory
import java.security.PrivateKey
import java.security.PublicKey
import java.security.Signature
import java.security.spec.X509EncodedKeySpec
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

    /**
     * Extracts the SubjectPublicKeyInfo from a PKCS#10 CSR so a renewal response
     * can be checked against the key that actually signed the request.
     */
    fun publicKeyFromPem(csrPem: String): PublicKey {
        val der = decodePem(csrPem)
        return KeyFactory.getInstance("EC")
            .generatePublic(X509EncodedKeySpec(extractPublicKeyDer(der)))
    }

    /** Returns the DER SubjectPublicKeyInfo embedded in a PKCS#10 CSR. */
    fun extractPublicKeyDer(der: ByteArray): ByteArray {
        val root = readElement(der, 0, der.size)
        require(root.tag == 0x30) { "CSR is not a DER SEQUENCE" }
        val requestInfo = readElement(der, root.contentStart, root.end)
        require(requestInfo.tag == 0x30) { "CSR request info is not a SEQUENCE" }

        var cursor = requestInfo.contentStart
        val version = readElement(der, cursor, requestInfo.end)
        require(version.tag == 0x02) { "CSR is missing its version" }
        cursor = version.end

        val subject = readElement(der, cursor, requestInfo.end)
        require(subject.tag == 0x30) { "CSR is missing its subject" }
        cursor = subject.end

        val spki = readElement(der, cursor, requestInfo.end)
        require(spki.tag == 0x30) { "CSR is missing SubjectPublicKeyInfo" }
        return der.copyOfRange(spki.start, spki.end)
    }

    private fun decodePem(pem: String): ByteArray {
        val body = pem
            .replace("-----BEGIN CERTIFICATE REQUEST-----", "")
            .replace("-----END CERTIFICATE REQUEST-----", "")
        return try {
            Base64.getMimeDecoder().decode(body)
        } catch (err: IllegalArgumentException) {
            throw IllegalArgumentException("CSR PEM is not valid base64: ${err.message}", err)
        }
    }

    private data class DerElement(
        val tag: Int,
        val start: Int,
        val contentStart: Int,
        val end: Int,
    )

    private fun readElement(data: ByteArray, offset: Int, limit: Int): DerElement {
        require(offset + 2 <= limit) { "truncated DER element" }
        val tag = data[offset].toInt() and 0xff
        var cursor = offset + 1
        val firstLength = data[cursor++].toInt() and 0xff
        val length = if (firstLength < 0x80) {
            firstLength
        } else {
            val lengthBytes = firstLength and 0x7f
            require(lengthBytes in 1..3) { "unsupported DER length" }
            require(cursor + lengthBytes <= limit) { "truncated DER length" }
            var value = 0
            repeat(lengthBytes) {
                value = (value shl 8) or (data[cursor++].toInt() and 0xff)
            }
            value
        }
        val contentStart = cursor
        val end = contentStart + length
        require(end in contentStart..limit) { "truncated DER content" }
        return DerElement(tag, offset, contentStart, end)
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
