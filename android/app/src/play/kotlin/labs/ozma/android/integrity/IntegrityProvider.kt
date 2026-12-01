package labs.ozma.android.integrity

import android.content.Context
import com.google.android.play.core.integrity.IntegrityManagerFactory
import com.google.android.play.core.integrity.IntegrityTokenRequest
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlin.coroutines.resume

/**
 * Google Play flavor integrity provider using Play Integrity API 1.4.0.
 */
object IntegrityProvider {
    suspend fun requestIntegrityVerdict(
        context: Context,
        nonceBase64: String,
    ): IntegrityVerdict = suspendCancellableCoroutine { cont ->
        val manager = IntegrityManagerFactory.create(context.applicationContext)
        val request = IntegrityTokenRequest.builder()
            .setNonce(nonceBase64)
            .build()

        manager.requestIntegrityToken(request)
            .addOnSuccessListener { response ->
                if (cont.isActive) {
                    cont.resume(IntegrityVerdict(provider = "play_integrity", token = response.token()))
                }
            }
            .addOnFailureListener {
                if (cont.isActive) {
                    cont.resume(IntegrityVerdict(provider = "play_integrity", token = null))
                }
            }
    }
}
