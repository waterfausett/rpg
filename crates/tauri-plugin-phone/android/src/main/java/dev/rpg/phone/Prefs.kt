package dev.rpg.phone

import android.content.Context
import org.json.JSONArray
import org.json.JSONObject

/** One banner: an unlock or a level-up. */
data class Banner(val tier: String, val title: String, val text: String, val xp: Long) {
    fun toJson(): JSONObject = JSONObject().put("tier", tier).put("title", title).put("text", text).put("xp", xp)

    companion object {
        fun fromJson(o: JSONObject) = Banner(o.optString("tier"), o.optString("title"), o.optString("text"), o.optLong("xp"))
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
