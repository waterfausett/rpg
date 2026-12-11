package dev.rpg.phone

import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.Typeface
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import org.json.JSONObject
import java.time.OffsetDateTime
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.time.format.FormatStyle
import java.util.Locale

/** Notification channels: unlocks (the banner fallback), the active quest, and the always-on service's own. */
object Notifications {
    /** Unlocks pop up over whatever is on screen (high importance), with the phone's sound... */
    const val UNLOCKS = "unlocks_popup"
    /** ...or quiet, when rpg plays the banner's own sound. */
    const val UNLOCKS_QUIET = "unlocks_popup_quiet"
    const val SERVICE = "background"
    /** The quest offer notification (one offer at a time), replaced by the answer. */
    const val OFFER_ID = 3
    /** The quest under way: ongoing and silent, kept up to date by every sync. */
    const val QUEST = "active_quest"
    const val QUEST_ID = 4
    /** Default-importance channels from earlier versions: an app can't raise a channel's
     *  importance, so they were replaced. */
    private val OLD = listOf("unlocks", "unlocks_quiet")
    private var nextId = 1000

    fun ensureChannels(ctx: Context) {
        val nm = ctx.getSystemService(NotificationManager::class.java)
        OLD.forEach { nm.deleteNotificationChannel(it) }
        nm.createNotificationChannel(
            NotificationChannel(UNLOCKS, "Achievement unlocks", NotificationManager.IMPORTANCE_HIGH).apply {
                description = "Unlocks without an rpg sound, with the phone's notification sound"
            },
        )
        nm.createNotificationChannel(
            NotificationChannel(UNLOCKS_QUIET, "Achievement unlocks with rpg sounds", NotificationManager.IMPORTANCE_HIGH).apply {
                description = "Unlocks that play their rpg sound instead of the notification sound"
                setSound(null, null)
            },
        )
        nm.createNotificationChannel(
            NotificationChannel(QUEST, "Active quest", NotificationManager.IMPORTANCE_LOW).apply {
                description = "The quest under way and its progress, until it's done or runs out"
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

    /** The tier's color: the banner's, gold for level-ups. */
    private fun color(tier: String): Int = BannerOverlay.TIERS[tier] ?: BannerOverlay.GOLD

    /** A round badge in the tier's color with its initial (or [glyph]), for the notification's large icon. */
    private fun badge(ctx: Context, tier: String, glyph: String? = null): Bitmap {
        val size = (64 * ctx.resources.displayMetrics.density).toInt()
        val bmp = Bitmap.createBitmap(size, size, Bitmap.Config.ARGB_8888)
        val c = Canvas(bmp)
        val r = size / 2f
        val paint = Paint(Paint.ANTI_ALIAS_FLAG)
        paint.color = 0xFF1A1206.toInt()
        c.drawCircle(r, r, r, paint)
        paint.style = Paint.Style.STROKE
        paint.strokeWidth = size * 0.07f
        paint.color = color(tier)
        c.drawCircle(r, r, r - paint.strokeWidth, paint)
        paint.style = Paint.Style.FILL
        paint.textAlign = Paint.Align.CENTER
        paint.textSize = size * 0.5f
        paint.typeface = Typeface.create(Typeface.SERIF, Typeface.BOLD)
        val initial = glyph ?: if (tier == "level up") "↑" else tier.take(1).uppercase()
        c.drawText(initial, r, r - (paint.descent() + paint.ascent()) / 2, paint)
        return bmp
    }

    /**
     * One notification per banner: the name as the title, the tier in the header (in its color,
     * with a matching badge), and the text and exp below. They pop up over whatever is on screen;
     * the first banner's sound plays. False when notifications aren't allowed.
     */
    fun post(ctx: Context, banners: List<Banner>): Boolean {
        if (banners.isEmpty()) return true
        if (!allowed(ctx)) return false
        ensureChannels(ctx)
        val nm = NotificationManagerCompat.from(ctx)
        // One sound and buzz for the batch (Sounds checks the ringer and Do Not Disturb).
        banners.firstOrNull { it.sound.isNotEmpty() }?.let { Sounds.alert(ctx, it.sound, it.volume) }
        for (b in banners) {
            val exp = if (b.xp > 0) "+%,d exp".format(b.xp) else ""
            val body = listOf(b.text, exp).filter { it.isNotEmpty() }.joinToString("\n")
            // A banner with an rpg sound posts quietly; one without keeps the notification sound.
            val n = NotificationCompat.Builder(ctx, if (b.sound.isNotEmpty()) UNLOCKS_QUIET else UNLOCKS)
                .setSmallIcon(R.drawable.rpg_stat_icon)
                .setColor(color(b.tier))
                .setLargeIcon(badge(ctx, b.tier))
                .setSubText(b.tier.replaceFirstChar { it.uppercase() })
                .setContentTitle(b.title)
                .setContentText(b.text.ifEmpty { exp })
                .setStyle(NotificationCompat.BigTextStyle().bigText(body))
                .setPriority(NotificationCompat.PRIORITY_HIGH)
                .setContentIntent(openApp(ctx))
                .setAutoCancel(true)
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

    private fun action(ctx: Context, action: String, name: String, code: Int): PendingIntent {
        val intent = Intent(ctx, QuestActionReceiver::class.java).setAction(action).putExtra(QuestActionReceiver.NAME, name)
        return PendingIntent.getBroadcast(ctx, code, intent, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
    }

    /**
     * A quest offer: pops up with Accept and Pass, and goes away at midnight, when an offer left
     * alone counts as passed. Tapping it opens rpg. False when notifications aren't allowed.
     */
    fun postOffer(ctx: Context, b: Banner): Boolean {
        if (!allowed(ctx)) return false
        ensureChannels(ctx)
        Sounds.alert(ctx, "", b.volume)
        val tier = b.tier.replaceFirstChar { it.uppercase() }
        val reward = if (b.xp > 0) "+%,d exp if you finish it today".format(b.xp) else ""
        val n = NotificationCompat.Builder(ctx, UNLOCKS_QUIET)
            .setSmallIcon(R.drawable.rpg_stat_icon)
            .setColor(color(b.tier))
            .setLargeIcon(badge(ctx, b.tier, "?"))
            .setSubText("$tier quest offer")
            .setContentTitle(b.title)
            .setContentText(b.text)
            .setStyle(NotificationCompat.BigTextStyle().bigText(listOf(b.text, reward).filter { it.isNotEmpty() }.joinToString("\n")))
            .setPriority(NotificationCompat.PRIORITY_HIGH)
            .setContentIntent(openApp(ctx))
            .addAction(0, "Accept", action(ctx, QuestActionReceiver.ACCEPT, b.title, 1))
            .addAction(0, "Pass", action(ctx, QuestActionReceiver.PASS, b.title, 2))
            .apply { if (b.expires > System.currentTimeMillis()) setTimeoutAfter(b.expires - System.currentTimeMillis()) }
            .build()
        return try {
            NotificationManagerCompat.from(ctx).notify(OFFER_ID, n)
            true
        } catch (e: SecurityException) {
            false
        }
    }

    /** Replaces the offer with what its button did; it clears itself after a few seconds. */
    fun questAnswered(ctx: Context, title: String, text: String) {
        if (!allowed(ctx)) return
        ensureChannels(ctx)
        val n = NotificationCompat.Builder(ctx, UNLOCKS_QUIET)
            .setSmallIcon(R.drawable.rpg_stat_icon)
            .setColor(BannerOverlay.GOLD)
            .setContentTitle(title)
            .setContentText(text)
            .setStyle(NotificationCompat.BigTextStyle().bigText(text))
            .setContentIntent(openApp(ctx))
            .setOnlyAlertOnce(true)
            .setAutoCancel(true)
            .setTimeoutAfter(8000)
            .build()
        try {
            NotificationManagerCompat.from(ctx).notify(OFFER_ID, n)
        } catch (e: SecurityException) {
            Log.w("rpg", "couldn't show the quest answer: ${e.message}")
        }
    }

    /**
     * The quest under way ([quest]: rpg-mobile's `ActiveQuest`) as an ongoing, silent
     * notification with each step's progress, gone at its deadline; null removes it.
     */
    fun showQuest(ctx: Context, quest: JSONObject?) {
        val nm = NotificationManagerCompat.from(ctx)
        if (quest == null) {
            nm.cancel(QUEST_ID)
            return
        }
        if (!allowed(ctx)) return
        ensureChannels(ctx)
        val deadline = runCatching { OffsetDateTime.parse(quest.optString("deadline")) }.getOrNull()
        val left = deadline?.let { it.toInstant().toEpochMilli() - System.currentTimeMillis() }
        if (left != null && left <= 0) {
            nm.cancel(QUEST_ID)
            return
        }
        val steps = quest.optJSONArray("steps")
        val lines = (0 until (steps?.length() ?: 0)).map { i ->
            val s = steps!!.getJSONObject(i)
            val need = s.optInt("need")
            val have = s.optInt("have").coerceAtMost(need)
            "${if (have >= need) "✓" else "·"} ${s.optString("label")}" + if (need > 1) "  %,d / %,d".format(have, need) else ""
        }
        val tier = quest.optString("tier")
        val until = deadline?.atZoneSameInstant(ZoneId.systemDefault())
            ?.format(DateTimeFormatter.ofLocalizedDateTime(FormatStyle.SHORT).withLocale(Locale.getDefault()))
        val reward = quest.optLong("reward")
        val foot = listOfNotNull(
            if (reward > 0) "+%,d exp".format(reward) else null,
            until?.let { "open until $it" },
        ).joinToString(" · ")
        val b = NotificationCompat.Builder(ctx, QUEST)
            .setSmallIcon(R.drawable.rpg_stat_icon)
            .setColor(color(tier))
            .setLargeIcon(badge(ctx, tier, "!"))
            .setSubText("${tier.replaceFirstChar { it.uppercase() }} quest")
            .setContentTitle(quest.optString("name"))
            .setContentText(lines.firstOrNull() ?: foot)
            .setStyle(NotificationCompat.BigTextStyle().bigText((lines + foot).filter { it.isNotEmpty() }.joinToString("\n")))
            .setContentIntent(openApp(ctx))
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setSilent(true)
            .setShowWhen(false)
            .setPriority(NotificationCompat.PRIORITY_LOW)
        // One step with a count: show it as a bar too.
        if (steps?.length() == 1) {
            val s = steps.getJSONObject(0)
            val need = s.optInt("need")
            if (need > 1) b.setProgress(need, s.optInt("have").coerceAtMost(need), false)
        }
        if (left != null) b.setTimeoutAfter(left)
        try {
            nm.notify(QUEST_ID, b.build())
        } catch (e: SecurityException) {
            Log.w("rpg", "couldn't show the active quest: ${e.message}")
        }
    }

    /** The offer was answered in the app: its notification goes. */
    fun cancelOffer(ctx: Context) {
        NotificationManagerCompat.from(ctx).cancel(OFFER_ID)
    }
}
