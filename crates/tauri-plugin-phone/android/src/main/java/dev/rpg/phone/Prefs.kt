package dev.rpg.phone

import android.content.Context
import org.json.JSONArray
import org.json.JSONObject

/**
 * One banner: an unlock, a level-up or a quest offer ([kind] [OFFER], which goes out as a
 * notification with Accept and Pass, and lapses at [expires], epoch millis), with the sound
 * file to play (empty: none) and its volume.
 */
data class Banner(
    val tier: String,
    val title: String,
    val text: String,
    val xp: Long,
    val sound: String = "",
    val volume: Float = 0.8f,
    val kind: String = "",
    val expires: Long = 0,
) {
    fun toJson(): JSONObject =
        JSONObject().put("tier", tier).put("title", title).put("text", text).put("xp", xp).put("sound", sound)
            .put("volume", volume.toDouble()).put("kind", kind).put("expires", expires)

    companion object {
        const val OFFER = "offer"

        fun fromJson(o: JSONObject) = Banner(
            o.optString("tier"),
            o.optString("title"),
            o.optString("text"),
            o.optLong("xp"),
            o.optString("sound"),
            o.optDouble("volume", 0.8).toFloat(),
            o.optString("kind"),
            o.optLong("expires"),
        )
    }
}

/** Small persisted state: the background mode and banners waiting for an unlocked screen. */
object Prefs {
    const val SCHEDULED = "scheduled"
    const val SERVICE = "service"

    private fun prefs(ctx: Context) = ctx.getSharedPreferences("rpg_phone", Context.MODE_PRIVATE)

    fun home(ctx: Context): String? = prefs(ctx).getString("home", null)

    fun setHome(ctx: Context, home: String) {
        prefs(ctx).edit().putString("home", home).apply()
    }

    fun mode(ctx: Context): String = prefs(ctx).getString("mode", SCHEDULED) ?: SCHEDULED

    fun setMode(ctx: Context, mode: String) {
        prefs(ctx).edit().putString("mode", mode).apply()
    }

    /** The last background sync that worked: when (epoch millis) and the local date then. */
    fun lastSync(ctx: Context): Pair<Long, String?> =
        prefs(ctx).getLong("synced_at", 0L) to prefs(ctx).getString("synced_date", null)

    fun setLastSync(ctx: Context, at: Long, date: String) {
        prefs(ctx).edit().putLong("synced_at", at).putString("synced_date", date).apply()
    }

    /** The title of the last achievement a background sync found, for the notification's quips. */
    fun lastAchievement(ctx: Context): String? = prefs(ctx).getString("last_achievement", null)

    fun setLastAchievement(ctx: Context, title: String) {
        prefs(ctx).edit().putString("last_achievement", title).apply()
    }

    @Synchronized
    fun enqueue(ctx: Context, banners: List<Banner>) {
        if (banners.isEmpty()) return
        val queue = JSONArray(prefs(ctx).getString("queue", "[]"))
        banners.forEach { queue.put(it.toJson()) }
        prefs(ctx).edit().putString("queue", queue.toString()).commit()
    }

    @Synchronized
    fun hasQueued(ctx: Context): Boolean = JSONArray(prefs(ctx).getString("queue", "[]")).length() > 0

    /** Removes and returns everything queued. */
    @Synchronized
    fun takeQueue(ctx: Context): List<Banner> {
        val queue = JSONArray(prefs(ctx).getString("queue", "[]"))
        prefs(ctx).edit().putString("queue", "[]").commit()
        return (0 until queue.length()).map { Banner.fromJson(queue.getJSONObject(it)) }
    }
}
