package labs.ozma.android.workers

import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.os.Build
import androidx.core.app.NotificationCompat
import androidx.work.BackoffPolicy
import androidx.work.Constraints
import androidx.work.CoroutineWorker
import androidx.work.Data
import androidx.work.ExistingPeriodicWorkPolicy
import androidx.work.NetworkType
import androidx.work.PeriodicWorkRequestBuilder
import androidx.work.WorkManager
import androidx.work.WorkerParameters
import labs.ozma.android.MainActivity
import labs.ozma.android.R
import labs.ozma.android.crypto.KeystoreIdentityManager
import labs.ozma.android.network.ControllerFleetClient
import labs.ozma.android.network.MobileApiException
import labs.ozma.android.network.PendingApproval
import java.util.concurrent.TimeUnit

/**
 * Background [CoroutineWorker] that polls `GET /api/v1/approvals/pending` and posts
 * high-priority Android notifications on the `ozma_approvals` channel when new pending
 * `ozma-agent` actions arrive.
 */
class ApprovalPollWorker(
    appContext: Context,
    params: WorkerParameters,
) : CoroutineWorker(appContext, params) {

    companion object {
        const val WORK_NAME = "ozma_approval_poll"
        const val CHANNEL_ID = "ozma_approvals"
        const val KEY_CONTROLLER_URL = "controller_url"
        const val KEY_CONTROLLER_PIN = "controller_pin"
        const val EXTRA_OPEN_TAB = "ozma_open_tab"
        const val TAB_APPROVALS = "approvals"

        private const val CONTROLLER_PREFS_NAME = "ozma_controller_prefs"
        private const val POLL_PREFS_NAME = "ozma_approval_poll_prefs"
        private const val PREF_SEEN_IDS = "seen_approval_ids"
        private const val NOTIF_BASE_ID = 3000

        /**
         * Schedules periodic background polling for pending `ozma-agent` approvals.
         */
        fun schedulePeriodic(
            context: Context,
            controllerUrl: String? = null,
            controllerPin: String? = null,
        ) {
            val constraints = Constraints.Builder()
                .setRequiredNetworkType(NetworkType.CONNECTED)
                .build()

            val builder = PeriodicWorkRequestBuilder<ApprovalPollWorker>(15, TimeUnit.MINUTES)
                .setConstraints(constraints)
                .setBackoffCriteria(BackoffPolicy.EXPONENTIAL, 5, TimeUnit.MINUTES)

            if (!controllerUrl.isNullOrBlank()) {
                val inputData = Data.Builder()
                    .putString(KEY_CONTROLLER_URL, controllerUrl)
                    .apply {
                        if (!controllerPin.isNullOrBlank()) {
                            putString(KEY_CONTROLLER_PIN, controllerPin)
                        }
                    }
                    .build()
                builder.setInputData(inputData)
            }

            val policy = if (!controllerUrl.isNullOrBlank()) {
                ExistingPeriodicWorkPolicy.UPDATE
            } else {
                ExistingPeriodicWorkPolicy.KEEP
            }

            WorkManager.getInstance(context.applicationContext).enqueueUniquePeriodicWork(
                WORK_NAME,
                policy,
                builder.build(),
            )
        }

        /**
         * Pure-Kotlin filter returning only approvals whose IDs have not yet been notified.
         */
        fun filterNewApprovals(
            approvals: List<PendingApproval>,
            seenIds: Set<String>,
        ): List<PendingApproval> = approvals.filter { it.id !in seenIds }
    }

    override suspend fun doWork(): Result {
        val identity = KeystoreIdentityManager(applicationContext)
        val cert = identity.loadMtlsCertificate() ?: return Result.success()
        val privateKey = identity.loadMtlsPrivateKey() ?: return Result.success()

        val controllerPrefs = applicationContext.getSharedPreferences(
            CONTROLLER_PREFS_NAME,
            Context.MODE_PRIVATE,
        )
        val controllerUrl = inputData.getString(KEY_CONTROLLER_URL)?.takeIf { it.isNotBlank() }
            ?: controllerPrefs.getString(KEY_CONTROLLER_URL, null)?.takeIf { it.isNotBlank() }
            ?: return Result.success()
        val controllerPin = inputData.getString(KEY_CONTROLLER_PIN)?.takeIf { it.isNotBlank() }
            ?: controllerPrefs.getString(KEY_CONTROLLER_PIN, null)?.takeIf { it.isNotBlank() }

        val client = ControllerFleetClient(
            baseUrl = controllerUrl,
            pinnedControllerSha256 = controllerPin,
            clientKeyProvider = { privateKey to cert },
        )

        val result = client.listPendingApprovals()
        if (result.isFailure) {
            val err = result.exceptionOrNull()
            return if (err is MobileApiException && (err.statusCode == 401 || err.statusCode == 403)) {
                Result.failure()
            } else {
                Result.retry()
            }
        }

        val approvals = result.getOrThrow()
        val pollPrefs = applicationContext.getSharedPreferences(POLL_PREFS_NAME, Context.MODE_PRIVATE)
        val seenIds = pollPrefs.getStringSet(PREF_SEEN_IDS, emptySet()).orEmpty()
        val newApprovals = filterNewApprovals(approvals, seenIds)

        pollPrefs.edit()
            .putStringSet(PREF_SEEN_IDS, approvals.map { it.id }.toSet())
            .apply()

        if (newApprovals.isNotEmpty()) {
            postApprovalNotifications(newApprovals)
        }

        return Result.success()
    }

    private fun postApprovalNotifications(newApprovals: List<PendingApproval>) {
        val nm = applicationContext.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            val channelName = runCatching {
                applicationContext.getString(R.string.notification_channel_approvals_name)
            }.getOrDefault("Agent Approvals")
            val channel = NotificationChannel(
                CHANNEL_ID,
                channelName,
                NotificationManager.IMPORTANCE_HIGH,
            ).apply {
                description = "High-priority alerts for pending ozma-agent approval requests"
                enableVibration(true)
            }
            nm.createNotificationChannel(channel)
        }

        val launchIntent = Intent(applicationContext, MainActivity::class.java).apply {
            flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
            putExtra(EXTRA_OPEN_TAB, TAB_APPROVALS)
        }
        val pendingIntent = PendingIntent.getActivity(
            applicationContext,
            NOTIF_BASE_ID,
            launchIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )

        for (approval in newApprovals) {
            val workstationPrefix = if (approval.workstation.isNotBlank()) {
                "${approval.workstation}: "
            } else {
                ""
            }
            val notification = NotificationCompat.Builder(applicationContext, CHANNEL_ID)
                .setSmallIcon(android.R.drawable.ic_dialog_alert)
                .setContentTitle("Approval Required: ${approval.agentName}")
                .setContentText("$workstationPrefix${approval.actionSummary}")
                .setStyle(
                    NotificationCompat.BigTextStyle()
                        .bigText("$workstationPrefix${approval.actionSummary}"),
                )
                .setPriority(NotificationCompat.PRIORITY_HIGH)
                .setCategory(NotificationCompat.CATEGORY_MESSAGE)
                .setContentIntent(pendingIntent)
                .setAutoCancel(true)
                .build()

            val notifId = NOTIF_BASE_ID + (approval.id.hashCode() and 0x0FFF)
            nm.notify(notifId, notification)
        }
    }
}
