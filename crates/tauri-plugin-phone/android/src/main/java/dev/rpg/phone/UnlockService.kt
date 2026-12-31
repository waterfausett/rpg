package dev.rpg.phone

import android.app.Notification
import android.app.NotificationManager
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.ServiceInfo
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.os.Build
import android.os.IBinder
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/**
 * `service` mode: stays running (with a permanent, minimal notification) so it hears the
 * phone being unlocked, which apps can't subscribe to otherwise. On each unlock it syncs and
 * shows whatever is queued, so banners appear the moment the screen is in use.
 */
class UnlockService : Service() {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main)

    /** Whether onCreate got the service into the foreground and registered its listeners. */
    private var started = false

    /** The quip showing now, so the next unlock says something else. */
    private var quip: String? = null

    private val onUnlock = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            val ctx = applicationContext
            Log.i("rpg", "phone unlocked")
            // Anything already queued shows now; then sync, and show what that unlocked.
            Presenter.flush(ctx)
            scope.launch {
                runCatching { refresh() }
                try {
                    Sync.run(ctx)
                } catch (e: Exception) {
                    Log.w("rpg", "sync on unlock failed: ${e.message}")
                }
                Presenter.flush(ctx)
            }
        }
    }

    /** Plugged in or out: sample the battery. */
    private val onPower = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            Battery.sample(applicationContext)
        }
    }

    /** Wi-Fi came or went: a visit may begin or end, timed now rather than at the next sync. */
    private val onWifi = object : ConnectivityManager.NetworkCallback() {
        override fun onAvailable(network: Network) = recheck(false)
        override fun onLost(network: Network) = recheck(true)

        private fun recheck(lost: Boolean) {
            scope.launch {
                // Let Android settle on what's connected now.
                delay(3_000)
                runCatching { Places.check(applicationContext, leftNow = lost) }
            }
        }
    }

    override fun onCreate() {
        super.onCreate()
        Notifications.ensureChannels(this)
        // No count yet: reading usage history is too slow for onCreate. The first unlock fills it in.
        val notification = notification(0)
        val type = if (Build.VERSION.SDK_INT >= 34) ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE else 0
        try {
            ServiceCompat.startForeground(this, ID, notification, type)
        } catch (e: IllegalStateException) {
            // Android restarts this sticky service by itself after the app's process ends (say,
            // cleared from recent apps), and from the background it may not go foreground
            // (ForegroundServiceStartNotAllowedException). Bow out quietly: the app starts the
            // service again next time it opens.
            Log.w("rpg", "unlock service can't start from the background: ${e.message}")
            started = false
            stopSelf()
            return
        }
        started = true
        // Exported: System UI sends USER_PRESENT, and to a non-exported receiver it isn't "the
        // system", so the broadcast would skip us. It's a protected broadcast, so only the
        // platform can send it anyway.
        ContextCompat.registerReceiver(this, onUnlock, IntentFilter(Intent.ACTION_USER_PRESENT), ContextCompat.RECEIVER_EXPORTED)
        val power = IntentFilter().apply {
            addAction(Intent.ACTION_POWER_CONNECTED)
            addAction(Intent.ACTION_POWER_DISCONNECTED)
        }
        ContextCompat.registerReceiver(this, onPower, power, ContextCompat.RECEIVER_EXPORTED)
        runCatching {
            val wifi = NetworkRequest.Builder().addTransportType(NetworkCapabilities.TRANSPORT_WIFI).build()
            getSystemService(ConnectivityManager::class.java)?.registerNetworkCallback(wifi, onWifi)
        }
    }

    /** The always-on notification, with a new quip for [unlocks] unlocks today. */
    private fun notification(unlocks: Int): Notification {
        val line = Quips.pick(unlocks, Prefs.lastAchievement(this), quip)
        quip = line
        return NotificationCompat.Builder(this, Notifications.SERVICE)
            .setSmallIcon(R.drawable.rpg_stat_icon)
            .setContentTitle("Watching you \uD83D\uDC40")
            .setContentText(line)
            .setStyle(NotificationCompat.BigTextStyle().bigText(line))
            .setContentIntent(Notifications.openApp(this))
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setPriority(NotificationCompat.PRIORITY_MIN)
            .build()
    }

    /** Swaps in a new quip, with today's unlocks from usage access. Silent: same id, alerting only once. */
    private suspend fun refresh() {
        if (!started) return
        val unlocks = withContext(Dispatchers.IO) { Usage.unlocksToday(applicationContext) } ?: 0
        getSystemService(NotificationManager::class.java)?.notify(ID, notification(unlocks))
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int =
        if (started) START_STICKY else START_NOT_STICKY

    override fun onDestroy() {
        runCatching { unregisterReceiver(onUnlock) }
        runCatching { unregisterReceiver(onPower) }
        runCatching { getSystemService(ConnectivityManager::class.java)?.unregisterNetworkCallback(onWifi) }
        scope.cancel()
        super.onDestroy()
    }

    override fun onBind(intent: Intent?): IBinder? = null

    private companion object {
        const val ID = 1
    }
}
