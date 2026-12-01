package dev.rpg.phone

import android.content.Context
import android.os.SystemClock
import android.util.Log
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import java.time.LocalDate
import java.time.ZoneId
import org.json.JSONObject

/** Background sync: read what the phone allows, record finished days, queue their banners. */
object Sync {
    private const val TAG = "rpg"
    private const val DAYS = 30
    private val lock = Mutex()

    /** Something to read is granted (steps, usage access or the call log). */
    suspend fun anything(ctx: Context): Boolean =
        Usage.allowed(ctx) || Calls.allowed(ctx) ||
            Health.available(ctx) && Health.granted(ctx).let { it.contains(Health.READ) || it.contains(Health.SLEEP) }

    /**
     * Steps, sleep, screen time and calls for the last [days] days, from whatever access is
     * granted, as the JSON rpg-mobile's `DailyData` expects: `{today, steps, sleep, screen, calls}`.
     */
    suspend fun collect(ctx: Context, days: Int): JSONObject {
        val out = JSONObject().put("today", LocalDate.now(ZoneId.systemDefault()).toString())
        if (Health.available(ctx)) {
            val granted = Health.granted(ctx)
            if (granted.contains(Health.READ)) out.put("steps", Health.dailySteps(ctx, days))
            if (granted.contains(Health.SLEEP)) out.put("sleep", Health.dailySleep(ctx, days))
        }
        withContext(Dispatchers.IO) {
            if (Usage.allowed(ctx)) {
                val scan = Usage.scan(ctx)
                for (k in listOf("screen", "breaks", "mornings", "nights")) out.put(k, scan.getJSONArray(k))
                scan.optJSONObject("tonight")?.let { out.put("tonight", it) }
            }
            if (Calls.allowed(ctx)) {
                out.put("calls", Calls.daily(ctx, days))
                out.put("callLog", Calls.recent(ctx, days))
            }
        }
        return out
    }

    /** Returns how many banners it queued. Does nothing without any access. */
    suspend fun run(ctx: Context): Int = lock.withLock {
        if (!anything(ctx)) return 0
        val t0 = SystemClock.elapsedRealtime()
        val data = collect(ctx, DAYS)
        val t1 = SystemClock.elapsedRealtime()
        val json = data.toString()
        val report = JSONObject(withContext(Dispatchers.IO) { Native.recordDays(Native.home(ctx), json) })
        val t2 = SystemClock.elapsedRealtime()
        if (report.has("error")) throw IllegalStateException(report.getString("error"))
        val banners = banners(report)
        Prefs.enqueue(ctx, banners)
        Log.i(
            TAG,
            "background sync: ${report.optInt("new_days")} new days, ${banners.size} banners; " +
                "read ${t1 - t0} ms (${json.length / 1024} KB), engine ${t2 - t1} ms",
        )
        banners.size
    }

    /** Finished quests, every unlock, the highest level reached, then a quest offer, from a `SyncReport`. */
    fun banners(report: JSONObject): List<Banner> {
        val out = mutableListOf<Banner>()
        val volume = report.optDouble("volume", 0.8).toFloat()
        // A JSON null reads as "null" with optString.
        fun sound(o: JSONObject, key: String = "sound") = if (o.isNull(key)) "" else o.optString(key)
        val quests = report.optJSONArray("quests")
        for (i in 0 until (quests?.length() ?: 0)) {
            val q = quests!!.getJSONObject(i)
            if (q.optString("status") == "completed") {
                out += Banner(q.optString("tier"), "Quest complete: ${q.optString("name")}", "", q.optLong("xp"), sound(q), volume)
            }
        }
        val unlocks = report.optJSONArray("unlocks")
        for (i in 0 until (unlocks?.length() ?: 0)) {
            val u = unlocks!!.getJSONObject(i)
            out += Banner(u.optString("tier"), u.optString("title"), u.optString("text"), u.optLong("xp"), sound(u), volume)
        }
        val levels = report.optJSONArray("level_ups")
        if (levels != null && levels.length() > 0) {
            out += Banner("level up", "Level ${levels.getInt(levels.length() - 1)}", "", 0, sound(report, "level_up_sound"), volume)
        }
        report.optJSONObject("offer")?.let { o ->
            val hint = if (o.isNull("hint")) o.optString("text") else o.optString("hint")
            // It's for today: it lapses at midnight.
            val expires = runCatching {
                LocalDate.parse(o.optString("date")).plusDays(1).atStartOfDay(ZoneId.systemDefault()).toInstant().toEpochMilli()
            }.getOrDefault(0L)
            out += Banner(o.optString("tier"), o.optString("name"), hint, o.optLong("reward"), kind = Banner.OFFER, expires = expires)
        }
        return out
    }
}
