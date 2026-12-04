package labs.ozma.android.crypto

import labs.ozma.android.network.MobileEnrollmentClient
import labs.ozma.android.network.RenewalProofBody
import labs.ozma.android.network.RenewalRequest
import labs.ozma.android.network.RenewalResponse

/**
 * End-to-end certificate rotation: new key + CSR, proof signed by the current
 * key, controller call, then atomic local swap. The old key remains the active
 * mTLS identity until [KeystoreIdentityManager.completeMtlsRenewal] commits.
 */
object MobileCertificateRenewal {

    fun renew(
        identity: KeystoreIdentityManager,
        client: MobileEnrollmentClient,
        nowEpochSeconds: Long = System.currentTimeMillis() / 1000L,
    ): Result<RenewalResponse> {
        val pending = try {
            identity.beginMtlsRenewal()
        } catch (e: Exception) {
            return Result.failure(e)
        }

        return try {
            val expiresAt = nowEpochSeconds + RenewalProof.PROOF_LIFETIME_SECONDS
            val payload = RenewalProof.buildPayload(
                oldCertSha256 = RenewalProof.certificateSha256Hex(pending.oldCertificate),
                newSpkiSha256 = pending.newSpkiSha256,
                userId = pending.identity.userId,
                deviceId = pending.identity.deviceId,
                timestamp = nowEpochSeconds,
                expiresAt = expiresAt,
            )
            val request = RenewalRequest(
                csrPem = pending.csrPem,
                proof = RenewalProofBody(
                    signatureBase64 = RenewalProof.signBase64(payload, pending.oldPrivateKey),
                    timestamp = nowEpochSeconds,
                    expiresAt = expiresAt,
                ),
                deviceId = pending.identity.deviceId,
            )

            val result = client.renew(request)
            result.fold(
                onSuccess = { response ->
                    identity.completeMtlsRenewal(
                        pending = pending,
                        certPem = response.clientCertificatePem,
                        caCertPem = response.caCertificatePem,
                    )
                    result
                },
                onFailure = {
                    identity.abortMtlsRenewal(pending)
                    result
                },
            )
        } catch (e: Exception) {
            identity.abortMtlsRenewal(pending)
            Result.failure(e)
        }
    }
}
