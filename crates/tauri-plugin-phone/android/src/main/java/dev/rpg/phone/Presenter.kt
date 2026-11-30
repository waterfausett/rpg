package dev.rpg.phone

import android.app.KeyguardManager
import android.content.Context
import android.os.PowerManager
import android.provider.Settings
import android.util.Log

/**
 * Shows queued banners. Drawn over other apps when that's allowed, but only on an unlocked
 * screen, so they're seen: while locked they stay queued for the next unlock. Without the
 * overlay permission they become notifications right away, which the lock screen shows anyway.
 */
object Presenter {
    fun unlocked(ctx: Context): Boolean {
        val power = ctx.getSystemService(PowerManager::class.java)
        val keyguard = ctx.getSystemService(KeyguardManager::class.java)
        return power.isInteractive && !keyguard.isKeyguardLocked
    }

    fun overlayAllowed(ctx: Context): Boolean = Settings.canDrawOverlays(ctx)

    fun flush(ctx: Context) {
        if (!Prefs.hasQueued(ctx)) return
        if (overlayAllowed(ctx)) {
            if (!unlocked(ctx)) {
                Log.i("rpg", "banners wait: screen locked")
                // The always-on service shows them on unlock; the scheduled mode checks back.
                if (Prefs.mode(ctx) == Prefs.SCHEDULED) Background.retryPresentSoon(ctx)
                return
            }
            val banners = Prefs.takeQueue(ctx)
            Log.i("rpg", "showing ${banners.size} banners over other apps")
            BannerOverlay.show(ctx, banners)
        } else {
            val banners = Prefs.takeQueue(ctx)
            if (!Notifications.post(ctx, banners)) Log.w("rpg", "dropped ${banners.size} banners: no overlay or notification permission")
        }
    }
}
