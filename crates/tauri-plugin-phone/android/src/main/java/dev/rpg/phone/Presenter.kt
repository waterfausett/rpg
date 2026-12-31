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
        val (offers, banners) = Prefs.takeQueue(ctx).partition { it.kind == Banner.OFFER }
        // A quest offer is answered from its notification, so it goes out at once and waits in
        // the shade (and on the lock screen).
        offers.lastOrNull()?.let { if (!Notifications.postOffer(ctx, it)) Log.w("rpg", "dropped a quest offer: no notification permission") }
        if (banners.isEmpty()) return
        if (overlayAllowed(ctx)) {
            if (!unlocked(ctx)) {
                Log.i("rpg", "banners wait: screen locked")
                Prefs.enqueue(ctx, banners)
                // The always-on service shows them on unlock; the scheduled mode checks back.
                if (Prefs.mode(ctx) == Prefs.SCHEDULED) Background.retryPresentSoon(ctx)
                return
            }
            Log.i("rpg", "showing ${banners.size} banners over other apps")
            BannerOverlay.show(ctx, banners)
        } else {
            if (!Notifications.post(ctx, banners)) Log.w("rpg", "dropped ${banners.size} banners: no overlay or notification permission")
        }
    }
}
