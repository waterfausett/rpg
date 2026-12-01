package dev.rpg.phone

import android.content.Context
import org.json.JSONArray
import org.json.JSONObject

/** One banner: an unlock or a level-up, with the sound file to play (empty: none) and its volume. */
data class Banner(
    val tier: String,
    val title: String,
    val text: String,
    val xp: Long,
    val sound: String = "",
    val volume: Float = 0.8f,
) {
    fun toJson(): JSONObject =
        JSONObject().put("tier", tier).put("title", title).put("text", text).put("xp", xp).put("sound", sound).put("volume", volume.toDouble())

    companion object {
        fun fromJson(o: JSONObject) = Banner(
            o.optString("tier"),
            o.optString("title"),
            o.optString("text"),
            o.optLong("xp"),
            o.optString("sound"),
            o.optDouble("volume", 0.8).toFloat(),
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
