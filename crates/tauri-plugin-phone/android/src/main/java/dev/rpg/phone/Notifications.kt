package dev.rpg.phone

import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat

/** Notification channels: unlocks (the banner fallback) and the always-on service's own. */
object Notifications {
    const val UNLOCKS = "unlocks"
    /** Unlocks that bring their own rpg sound: the channel stays quiet and rpg plays it. */
    const val UNLOCKS_QUIET = "unlocks_quiet"
    const val SERVICE = "background"
    private var nextId = 1000

    fun ensureChannels(ctx: Context) {
        val nm = ctx.getSystemService(NotificationManager::class.java)
        nm.createNotificationChannel(NotificationChannel(UNLOCKS, "Achievement unlocks", NotificationManager.IMPORTANCE_DEFAULT))
        nm.createNotificationChannel(
            NotificationChannel(UNLOCKS_QUIET, "Achievement unlocks with rpg sounds", NotificationManager.IMPORTANCE_DEFAULT).apply {
                description = "Unlocks that play their rpg sound instead of the notification sound"
                setSound(null, null)
            },
        )
        nm.createNotificationChannel(
            NotificationChannel(SERVICE, "Unlock watcher", NotificationManager.IMPORTANCE_MIN).apply {
                description = "Shown while rpg waits to show banners the moment you unlock your phone"
            },
        )
    }

    fun allowed(ctx: Context): Boolean = NotificationManagerCompat.from(ctx).areNotificationsEnabled()

    fun openApp(ctx: Context): PendingIntent? {
        val intent = ctx.packageManager.getLaunchIntentForPackage(ctx.packageName) ?: return null
        intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TOP)
        return PendingIntent.getActivity(ctx, 0, intent, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
    }

    /** One notification per banner, and the first banner's sound. False when notifications aren't allowed. */
    fun post(ctx: Context, banners: List<Banner>): Boolean {
        if (banners.isEmpty()) return true
        if (!allowed(ctx)) return false
        ensureChannels(ctx)
        val nm = NotificationManagerCompat.from(ctx)
        // One sound and buzz for the batch (Sounds checks the ringer and Do Not Disturb).
        banners.firstOrNull { it.sound.isNotEmpty() }?.let { Sounds.alert(ctx, it.sound, it.volume) }
        for (b in banners) {
            val body = listOf(b.text, if (b.xp > 0) "+%,d exp".format(b.xp) else "").filter { it.isNotEmpty() }.joinToString(" ")
            // A banner with an rpg sound posts quietly; one without keeps the notification sound.
            val n = NotificationCompat.Builder(ctx, if (b.sound.isNotEmpty()) UNLOCKS_QUIET else UNLOCKS)
                .setSmallIcon(R.drawable.rpg_stat_icon)
                .setContentTitle("${b.title} · ${b.tier.replaceFirstChar { it.uppercase() }}")
                .setContentText(body)
                .setStyle(NotificationCompat.BigTextStyle().bigText(body))
                .setContentIntent(openApp(ctx))
                .setAutoCancel(true)
                .setGroup(UNLOCKS)
                .build()
            try {
                // Ids only need to differ from recent ones, across process restarts too.
                nm.notify(((System.currentTimeMillis() / 10) % 1_000_000).toInt() * 10 + (nextId++ % 10), n)
            } catch (e: SecurityException) {
                return false
            }
        }
        return true
    }
}
