package labs.ozma.android.crypto

import java.security.MessageDigest
import java.security.PrivateKey
import java.security.Signature
import java.security.cert.X509Certificate
import java.util.Base64

data class CertificateIdentity(
    val userId: String,
    val deviceId: String,
) {
    val commonName: String get() = "$userId:$deviceId"
}

/**
 * Controller-compatible renewal proof-of-possession.
 *
 * Mirrors `build_renew_proof_payload` in `controller/mobile_enrollment.py`: the
 * signed bytes are domain-separated, newline-delimited, and use exactly the
 * same field order and decimal integer encoding. Never replace this with JSON.
 */
object RenewalProof {
    const val DOMAIN = "ozma-mobile-renew-proof-v1"
    const val PROOF_LIFETIME_SECONDS = 300L

    fun buildPayload(
        oldCertSha256: String,
        newSpkiSha256: String,
        userId: String,
        deviceId: String,
        timestamp: Long,
        expiresAt: Long,
    ): ByteArray {
        val fields = listOf(
            DOMAIN,
            "old_cert_sha256=$oldCertSha256",
            "new_spki_sha256=$newSpkiSha256",
            "user_id=$userId",
            "device_id=$deviceId",
            "timestamp=$timestamp",
            "expires_at=$expiresAt",
        )
        return (fields.joinToString("\n") + "\n").toByteArray(Charsets.UTF_8)
    }

    fun sha256Hex(data: ByteArray): String =
        MessageDigest.getInstance("SHA-256")
            .digest(data)
            .joinToString("") { (it.toInt() and 0xff).toString(16).padStart(2, '0') }

    fun certificateSha256Hex(certificate: X509Certificate): String =
        sha256Hex(certificate.encoded)

    /** ECDSA P-256/SHA-256 over [payload], DER-encoded as the controller expects. */
    fun sign(payload: ByteArray, currentPrivateKey: PrivateKey): ByteArray =
        Signature.getInstance("SHA256withECDSA").run {
            initSign(currentPrivateKey)
            update(payload)
            sign()
        }

    fun signBase64(payload: ByteArray, currentPrivateKey: PrivateKey): String =
        Base64.getEncoder().encodeToString(sign(payload, currentPrivateKey))

    /**
     * Parses the controller-issued `CN=<user_id>:<device_id>` subject. The
     * current certificate is the authoritative source for both identifiers,
     * including for installations that enrolled before ids were persisted.
     */
    fun parseIdentity(certificate: X509Certificate): CertificateIdentity =
        parseIdentityCommonName(
            extractCommonName(certificate.subjectX500Principal.name),
        )

    private fun extractCommonName(distinguishedName: String): String {
        var searchFrom = 0
        while (true) {
            val index = distinguishedName.indexOf("CN=", searchFrom)
            if (index < 0) {
                throw IllegalStateException("mTLS certificate has no CN")
            }
            if (index == 0 || distinguishedName[index - 1] == ',') {
                val valueStart = index + 3
                var end = valueStart
                while (end < distinguishedName.length) {
                    if (distinguishedName[end] == ',' && distinguishedName[end - 1] != '\\') break
                    end++
                }
                return unescapeRfc2253(distinguishedName.substring(valueStart, end))
            }
            searchFrom = index + 1
        }
    }

    private fun unescapeRfc2253(value: String): String {
        val result = StringBuilder(value.length)
        var index = 0
        while (index < value.length) {
            val current = value[index]
            if (current != '\\' || index + 1 >= value.length) {
                result.append(current)
                index++
                continue
            }
            val next = value[index + 1]
            if (next in " #,+=;<>\\\"") {
                result.append(next)
                index += 2
            } else if (next.isHexDigit() && index + 2 < value.length && value[index + 2].isHexDigit()) {
                result.append(value.substring(index + 1, index + 3).toInt(16).toChar())
                index += 3
            } else {
                result.append(next)
                index += 2
            }
        }
        return result.toString()
    }

    private fun Char.isHexDigit(): Boolean =
        this in '0'..'9' || this in 'a'..'f' || this in 'A'..'F'

    fun parseIdentityCommonName(commonName: String): CertificateIdentity {
        val separator = commonName.indexOf(':')
        if (separator <= 0 || separator == commonName.lastIndex) {
            throw IllegalStateException(
                "mTLS certificate CN must be <user_id>:<device_id>, got $commonName",
            )
        }
        return CertificateIdentity(
            userId = commonName.substring(0, separator),
            deviceId = commonName.substring(separator + 1),
        )
    }
}
