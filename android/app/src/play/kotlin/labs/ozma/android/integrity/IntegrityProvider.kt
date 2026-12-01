package labs.ozma.android.integrity

import android.content.Context
import com.google.android.gms.tasks.Task
import com.google.android.play.core.integrity.IntegrityManagerFactory
import com.google.android.play.core.integrity.IntegrityTokenRequest
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlin.coroutines.resume

/**
 * Google Play flavor integrity provider using Play Integrity API 1.4.0.
 * Gracefully falls back to an error/unavailable [IntegrityVerdict] if Google Play
 * Services is absent, disabled, or throws during token acquisition.
 */
object IntegrityProvider {

    suspend fun requestIntegrityVerdict(
        context: Context,
        nonceBase64: String,
    ): IntegrityVerdict {
        if (nonceBase64.isBlank()) {
            return IntegrityVerdict(
                provider = "play_integrity_error",
                token = null,
                error = "integrity nonce must not be blank",
            )
        }

        return try {
            val manager = IntegrityManagerFactory.create(context.applicationContext)
            val request = IntegrityTokenRequest.builder()
                .setNonce(nonceBase64)
                .build()

            val response = manager.requestIntegrityToken(request).awaitResult()
            response.fold(
                onSuccess = { tokenResponse ->
                    val token = tokenResponse.token()
                    if (token.isNullOrBlank()) {
                        IntegrityVerdict(
                            provider = "play_integrity_error",
                            token = null,
                            error = "empty Play Integrity token",
                        )
                    } else {
                        IntegrityVerdict(
                            provider = "play_integrity",
                            token = token,
                        )
                    }
                },
                onFailure = { err ->
                    IntegrityVerdict(
                        provider = "play_integrity_unavailable",
                        token = null,
                        error = err.message ?: err::class.simpleName ?: "play_integrity_failed",
                    )
                },
            )
        } catch (ce: CancellationException) {
            throw ce
        } catch (t: Throwable) {
            IntegrityVerdict(
                provider = "play_integrity_unavailable",
                token = null,
                error = t.message ?: t::class.simpleName ?: "play_services_unavailable",
            )
        }
    }

    private suspend fun <T> Task<T>.awaitResult(): Result<T> =
        suspendCancellableCoroutine { cont ->
            addOnSuccessListener { value ->
                if (cont.isActive) {
                    cont.resume(Result.success(value))
                }
            }
            addOnFailureListener { exc ->
                if (cont.isActive) {
                    cont.resume(Result.failure(exc))
                }
            }
            addOnCanceledListener {
                if (cont.isActive) {
                    cont.resume(Result.failure(IllegalStateException("Play Integrity task cancelled")))
                }
            }
        }
}
