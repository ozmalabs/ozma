package labs.ozma.android.workers

import android.app.NotificationChannel
import android.app.NotificationManager
import android.content.Context
import android.os.Build
import android.util.Base64
import androidx.core.app.NotificationCompat
import androidx.work.BackoffPolicy
import androidx.work.Constraints
import androidx.work.CoroutineWorker
import androidx.work.ExistingPeriodicWorkPolicy
import androidx.work.NetworkType
import androidx.work.PeriodicWorkRequestBuilder
import androidx.work.WorkManager
import androidx.work.WorkerParameters
import labs.ozma.android.R
import labs.ozma.android.crypto.KeystoreIdentityManager
import labs.ozma.android.network.MobileApiException
import labs.ozma.android.network.MobileEnrollmentClient
import java.security.KeyStore
import java.util.concurrent.TimeUnit

enum class CertLifecycleState {
    OK,
    RENEW_RECOMMENDED,
    EXPIRY_WARNING_7D,
    EXPIRY_PERSISTENT_3D,
    EXPIRED_DEGRADED,
}

data class RenewalDecision(
    val state: CertLifecycleState,
    val shouldAttemptRenewal: Boolean,
    val remainingDays: Long,
)

/**
 * Pure-Kotlin certificate lifecycle evaluator and `WorkManager` scheduler for
 * 30-day mTLS certificates (day-15 renewal, 7-day in-app warning, 3-day persistent notification).
 */
object RenewalSchedule {
    const val WORK_NAME = "ozma_cert_renewal"
    const val CERT_LIFETIME_DAYS = 30L
    const val RENEWAL_START_DAY = 15L
    const val WARNING_DAYS = 7L
    const val PERSISTENT_WARNING_DAYS = 3L
    private const val MILLIS_PER_DAY = 86_400_000L

    fun evaluate(
        issuedAtEpochMs: Long,
        expiresAtEpochMs: Long,
        nowEpochMs: Long = System.currentTimeMillis(),
    ): RenewalDecision {
        val remainingMs = expiresAtEpochMs - nowEpochMs
        if (remainingMs <= 0L) {
            return RenewalDecision(
                state = CertLifecycleState.EXPIRED_DEGRADED,
                shouldAttemptRenewal = true,
                remainingDays = 0L,
            )
        }

        val remainingDays = remainingMs / MILLIS_PER_DAY
        val elapsedDays = ((nowEpochMs - issuedAtEpochMs).coerceAtLeast(0L)) / MILLIS_PER_DAY
        val pastDay15 = elapsedDays >= RENEWAL_START_DAY || remainingDays <= (CERT_LIFETIME_DAYS - RENEWAL_START_DAY)

        val state = when {
            remainingDays <= PERSISTENT_WARNING_DAYS -> CertLifecycleState.EXPIRY_PERSISTENT_3D
            remainingDays <= WARNING_DAYS -> CertLifecycleState.EXPIRY_WARNING_7D
            pastDay15 -> CertLifecycleState.RENEW_RECOMMENDED
            else -> CertLifecycleState.OK
        }

        return RenewalDecision(
            state = state,
            shouldAttemptRenewal = pastDay15,
            remainingDays = remainingDays,
        )
    }

    fun schedulePeriodic(context: Context) {
        val constraints = Constraints.Builder()
            .setRequiredNetworkType(NetworkType.CONNECTED)
            .build()

        val request = PeriodicWorkRequestBuilder<CertRenewalWorker>(12, TimeUnit.HOURS)
            .setConstraints(constraints)
            .setBackoffCriteria(BackoffPolicy.EXPONENTIAL, 15, TimeUnit.MINUTES)
            .build()

        WorkManager.getInstance(context.applicationContext).enqueueUniquePeriodicWork(
            WORK_NAME,
            ExistingPeriodicWorkPolicy.KEEP,
            request,
        )
    }
}

/**
 * Background worker that checks mTLS certificate expiry and performs day-15+ mTLS renewal
 * via `POST /api/v1/mobile/renew`.
 */
class CertRenewalWorker(
    appContext: Context,
    params: WorkerParameters,
) : CoroutineWorker(appContext, params) {

    companion object {
        const val KEY_CONTROLLER_URL = "controller_url"
        const val KEY_CONTROLLER_PIN = "controller_pin"
        private const val NOTIF_ID_EXPIRY = 2001
    }

    override suspend fun doWork(): Result {
        val identity = KeystoreIdentityManager(applicationContext)
        val cert = identity.loadMtlsCertificate() ?: return Result.success()
        val privateKey = identity.loadMtlsPrivateKey() ?: return Result.success()

        val decision = RenewalSchedule.evaluate(
            issuedAtEpochMs = cert.notBefore.time,
            expiresAtEpochMs = cert.notAfter.time,
        )

        if (!decision.shouldAttemptRenewal) {
            return Result.success()
        }

        val controllerUrl = inputData.getString(KEY_CONTROLLER_URL)
        val controllerPin = inputData.getString(KEY_CONTROLLER_PIN)
        if (!controllerUrl.isNullOrBlank()) {
            val ks = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
            val pubKeyDer = ks.getCertificate("ozma_mtls_p256")?.publicKey?.encoded
            if (pubKeyDer != null) {
                val client = MobileEnrollmentClient(
                    baseUrl = controllerUrl,
                    pinnedControllerSha256 = controllerPin,
                    clientKeyProvider = { privateKey to cert },
                )
                val pubBase64 = Base64.encodeToString(pubKeyDer, Base64.NO_WRAP)
                val result = client.renew(pubBase64)
                if (result.isSuccess) {
                    identity.storeSignedMtlsCertificatePem(result.getOrThrow().clientCertificatePem)
                    return Result.success()
                }
                val err = result.exceptionOrNull()
                if (err is MobileApiException && (err.statusCode == 401 || err.statusCode == 403)) {
                    postExpiryNotification(decision)
                    return Result.failure()
                }
                postExpiryNotification(decision)
                return Result.retry()
            }
        }

        postExpiryNotification(decision)
        return Result.success()
    }

    private fun postExpiryNotification(decision: RenewalDecision) {
        if (decision.state != CertLifecycleState.EXPIRY_WARNING_7D &&
            decision.state != CertLifecycleState.EXPIRY_PERSISTENT_3D &&
            decision.state != CertLifecycleState.EXPIRED_DEGRADED
        ) {
            return
        }

        val nm = applicationContext.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        val channelId = applicationContext.getString(R.string.notification_channel_cert_id)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            val channel = NotificationChannel(
                channelId,
                applicationContext.getString(R.string.notification_channel_cert_name),
                NotificationManager.IMPORTANCE_DEFAULT,
            )
            nm.createNotificationChannel(channel)
        }

        val persistent = decision.state == CertLifecycleState.EXPIRY_PERSISTENT_3D ||
            decision.state == CertLifecycleState.EXPIRED_DEGRADED
        val text = if (decision.remainingDays <= 0L) {
            "Ozma device certificate has expired. Re-enroll to restore mesh access."
        } else {
            "Ozma device certificate expires in ${decision.remainingDays} day(s)."
        }

        val notification = NotificationCompat.Builder(applicationContext, channelId)
            .setSmallIcon(android.R.drawable.ic_dialog_info)
            .setContentTitle("Ozma Certificate Renewal")
            .setContentText(text)
            .setOngoing(persistent)
            .setAutoCancel(!persistent)
            .build()

        nm.notify(NOTIF_ID_EXPIRY, notification)
    }
}
