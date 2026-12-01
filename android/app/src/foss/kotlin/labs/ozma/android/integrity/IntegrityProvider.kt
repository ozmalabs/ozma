package labs.ozma.android.integrity

import android.content.Context

/**
 * FOSS / F-Droid flavor integrity provider: zero Google Play Services dependencies.
 * Enrollment relies on Android Key Attestation + single-use QR enrollment token.
 */
object IntegrityProvider {
    suspend fun requestIntegrityVerdict(
        context: Context,
        nonceBase64: String,
    ): IntegrityVerdict = IntegrityVerdict(provider = "foss", token = null)
}
