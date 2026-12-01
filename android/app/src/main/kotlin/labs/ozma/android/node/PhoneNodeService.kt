package labs.ozma.android.node

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder
import androidx.core.app.NotificationCompat
import androidx.core.content.ContextCompat
import labs.ozma.android.MainActivity

/**
 * Foreground service (`connectedDevice`) that keeps the Phone-as-Ozma-Node
 * session alive with a persistent notification and an `ACTION_STOP` control.
 */
class PhoneNodeService : Service() {

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        ensureNotificationChannel()
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == ACTION_STOP) {
            isRunning = false
            stopForeground(STOP_FOREGROUND_REMOVE)
            stopSelf()
            return START_NOT_STICKY
        }

        val nodeId = intent?.getStringExtra(EXTRA_NODE_ID)
            ?.takeIf { it.isNotBlank() }
            ?: DEFAULT_NODE_ID
        val notification = buildNotification(nodeId)

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            startForeground(
                NOTIFICATION_ID,
                notification,
                ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE,
            )
        } else {
            startForeground(NOTIFICATION_ID, notification)
        }
        isRunning = true
        return START_STICKY
    }

    override fun onDestroy() {
        isRunning = false
        super.onDestroy()
    }

    private fun ensureNotificationChannel() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) return
        val nm = getSystemService(Context.NOTIFICATION_SERVICE) as? NotificationManager ?: return
        val channel = NotificationChannel(
            CHANNEL_ID,
            CHANNEL_NAME,
            NotificationManager.IMPORTANCE_LOW,
        ).apply {
            description = "Keeps Ozma Phone Node camera and audio uplinks active"
        }
        nm.createNotificationChannel(channel)
    }

    private fun buildNotification(nodeId: String): Notification {
        val openAppIntent = Intent(this, MainActivity::class.java).apply {
            flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
        }
        val openPendingIntent = PendingIntent.getActivity(
            this,
            0,
            openAppIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )

        val stopIntent = Intent(this, PhoneNodeService::class.java).apply {
            action = ACTION_STOP
        }
        val stopPendingIntent = PendingIntent.getService(
            this,
            1,
            stopIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )

        return NotificationCompat.Builder(this, CHANNEL_ID)
            .setSmallIcon(android.R.drawable.ic_dialog_info)
            .setContentTitle("Ozma Phone Node Active")
            .setContentText("Keep-alive service running for $nodeId")
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setContentIntent(openPendingIntent)
            .addAction(0, "Stop", stopPendingIntent)
            .build()
    }

    companion object {
        const val CHANNEL_ID = "ozma_phone_node"
        const val CHANNEL_NAME = "Ozma Phone Node"
        const val NOTIFICATION_ID = 4102
        const val ACTION_START = "labs.ozma.android.action.START_PHONE_NODE"
        const val ACTION_STOP = "labs.ozma.android.action.STOP_PHONE_NODE"
        const val EXTRA_NODE_ID = "node_id"
        private const val DEFAULT_NODE_ID = "phone-node"

        @Volatile
        var isRunning: Boolean = false
            private set

        /**
         * Starts [PhoneNodeService] as a foreground service for [nodeId].
         */
        fun start(context: Context, nodeId: String = DEFAULT_NODE_ID) {
            val intent = Intent(context, PhoneNodeService::class.java).apply {
                action = ACTION_START
                putExtra(EXTRA_NODE_ID, nodeId)
            }
            ContextCompat.startForegroundService(context, intent)
        }

        /**
         * Stops [PhoneNodeService].
         */
        fun stop(context: Context) {
            isRunning = false
            context.stopService(Intent(context, PhoneNodeService::class.java))
        }
    }
}
