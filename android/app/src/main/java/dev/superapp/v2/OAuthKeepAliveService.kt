/**
 * Short-lived Android foreground service (`shortService`, API 34+) that keeps the Superapp
 * process out of Android's Cached App Freezer / Samsung Freecess while the user completes
 * RFC 8252 loopback Gmail OAuth (`http://127.0.0.1:<port>/callback`) in Chrome / Custom Tabs.
 *
 * Lifecycle guarantees:
 * - Started strictly while `MainActivity` is in the foreground (right before launching OAuth).
 * - Automatically stopped on `dev.superapp.v2:/oauth2complete`, on `oauthFinished` from Rust
 *   `MailEngine`, on `Activity.onDestroy()`, on system `onTimeout()`, and by a 170s safety timer
 *   strictly below Android's 3-minute `shortService` budget.
 */
package dev.superapp.v2

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.util.Log

class OAuthKeepAliveService : Service() {
    private val mainHandler = Handler(Looper.getMainLooper())
    private val autoStopRunnable = Runnable {
        Log.i(TAG, "OAuth keep-alive safety timer reached; stopping service")
        stopSelf()
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == ACTION_STOP) {
            stopSelf()
            return START_NOT_STICKY
        }

        ensureNotificationChannel()
        val notification = buildNotification()
        runCatching {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
                startForeground(
                    NOTIFICATION_ID,
                    notification,
                    ServiceInfo.FOREGROUND_SERVICE_TYPE_SHORT_SERVICE,
                )
            } else {
                startForeground(NOTIFICATION_ID, notification)
            }
        }.onFailure { err ->
            Log.w(TAG, "Failed to enter foreground for OAuth keep-alive", err)
            stopSelf()
            return START_NOT_STICKY
        }

        mainHandler.removeCallbacks(autoStopRunnable)
        mainHandler.postDelayed(autoStopRunnable, SAFETY_TIMEOUT_MS)
        return START_NOT_STICKY
    }

    override fun onTimeout(startId: Int) {
        stopSelf(startId)
    }

    override fun onTimeout(startId: Int, fgsType: Int) {
        stopSelf(startId)
    }

    override fun onDestroy() {
        mainHandler.removeCallbacks(autoStopRunnable)
        runCatching { stopForeground(STOP_FOREGROUND_REMOVE) }
        super.onDestroy()
    }

    private fun ensureNotificationChannel() {
        val nm = getSystemService(NotificationManager::class.java) ?: return
        if (nm.getNotificationChannel(CHANNEL_ID) != null) return
        val channel = NotificationChannel(
            CHANNEL_ID,
            "Account Sign-In",
            NotificationManager.IMPORTANCE_LOW,
        ).apply {
            description = "Keeps Superapp awake briefly while completing browser OAuth sign-in"
            setShowBadge(false)
        }
        nm.createNotificationChannel(channel)
    }

    private fun buildNotification(): Notification {
        val returnIntent = Intent(this, MainActivity::class.java).apply {
            flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
        }
        val pending = PendingIntent.getActivity(
            this,
            0,
            returnIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        return Notification.Builder(this, CHANNEL_ID)
            .setContentTitle("Connecting Gmail")
            .setContentText("Waiting for Google sign-in callback…")
            .setSmallIcon(R.drawable.ic_launcher_monochrome)
            .setOngoing(true)
            .setContentIntent(pending)
            .build()
    }

    companion object {
        private const val TAG = "OAuthKeepAliveService"
        private const val CHANNEL_ID = "superapp_oauth_signin"
        private const val NOTIFICATION_ID = 4201
        private const val ACTION_STOP = "dev.superapp.v2.action.STOP_OAUTH_KEEP_ALIVE"
        // Strictly under Android 14+'s 180s `shortService` limit and Rust's 180s loopback timeout.
        private const val SAFETY_TIMEOUT_MS = 170_000L

        fun start(context: Context) {
            val appCtx = context.applicationContext
            runCatching {
                val intent = Intent(appCtx, OAuthKeepAliveService::class.java)
                appCtx.startForegroundService(intent)
            }.onFailure { err ->
                Log.w(TAG, "Unable to start OAuth keep-alive foreground service", err)
            }
        }

        fun stop(context: Context) {
            val appCtx = context.applicationContext
            runCatching {
                appCtx.stopService(Intent(appCtx, OAuthKeepAliveService::class.java))
            }.onFailure { err ->
                Log.w(TAG, "Unable to stop OAuth keep-alive foreground service", err)
            }
        }
    }
}
