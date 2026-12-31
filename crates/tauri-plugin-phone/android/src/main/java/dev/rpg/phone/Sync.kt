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
import java.time.temporal.ChronoUnit
import org.json.JSONObject

/** Background sync: read what the phone allows, record finished days, queue their banners. */
object Sync {
    private const val TAG = "rpg"
    private const val DAYS = 30
    /** A background sync this soon after the last one is skipped (unlocks come in bursts). */
    private const val MIN_GAP_MS = 2 * 60_000L
    private val lock = Mutex()

    /**
     * Something to read is granted (steps, sleep, workouts, usage access, the call log or
     * photos), a device or network is tagged, or the battery has been sampled.
     */
    suspend fun anything(ctx: Context): Boolean =
        Battery.tracking(ctx) || Devices.tracking(ctx) || Places.tracking(ctx) || Motion.tracking(ctx) || Usage.allowed(ctx) || Calls.allowed(ctx) || Photos.allowed(ctx) ||
            Health.available(ctx) && Health.granted(ctx).let { it.contains(Health.READ) || it.contains(Health.SLEEP) || it.contains(Health.EXERCISE) }

    /**
     * Steps, sleep, screen time, calls and photos for the last [days] days, from whatever access
     * is granted, as the JSON rpg-mobile's `DailyData` expects: `{today, steps, sleep, screen, calls, ...}`.
     */
    suspend fun collect(ctx: Context, days: Int, timing: MutableMap<String, Long>? = null): JSONObject {
        val usageDays = minOf(Usage.DAYS, days)
        val out = JSONObject().put("today", LocalDate.now(ZoneId.systemDefault()).toString())
        // Each source's time, in ms, for the log.
        suspend fun <T> timed(name: String, f: suspend () -> T): T {
            val t = SystemClock.elapsedRealtime()
            return f().also { timing?.put(name, SystemClock.elapsedRealtime() - t) }
        }
        // Fresh readings first: the battery now, and whether a visit began or ended.
        withContext(Dispatchers.IO) {
            Battery.sample(ctx)
            Places.check(ctx)
        }
        val granted = timed("access") { if (Health.available(ctx)) Health.granted(ctx) else emptySet() }
        if (granted.contains(Health.READ)) out.put("steps", timed("steps") { Health.dailySteps(ctx, days) })
        if (granted.contains(Health.SLEEP)) out.put("sleep", timed("sleep") { Health.dailySleep(ctx, days) })
        if (granted.contains(Health.EXERCISE)) {
            out.put("workouts", timed("workouts") { Health.workouts(ctx, days, granted.contains(Health.DISTANCE)) })
        }
        withContext(Dispatchers.IO) {
            if (Usage.allowed(ctx)) {
                val scan = timed("usage") { Usage.scan(ctx, usageDays) }
                for (k in listOf("screen", "breaks", "mornings", "nights")) out.put(k, scan.getJSONArray(k))
                scan.optJSONObject("tonight")?.let { out.put("tonight", it) }
            }
            if (Calls.allowed(ctx)) {
                out.put("calls", timed("calls") { Calls.daily(ctx, days) })
                out.put("callLog", timed("call log") { Calls.recent(ctx, days) })
            }
            if (Devices.tracking(ctx)) out.put("devices", Devices.sessions(ctx, days))
            if (Places.tracking(ctx)) out.put("visits", Places.visits(ctx, days))
            if (Motion.tracking(ctx)) out.put("moves", Motion.moves(ctx, days))
            out.put("battery", Battery.days(ctx, days))
            if (Photos.allowed(ctx)) {
                val scan = timed("photos") { Photos.scan(ctx, days) }
                out.put("photos", scan.getJSONArray("daily"))
                out.put("photoLog", scan.getJSONArray("log"))
            }
        }
        return out
    }

    /**
     * How many days back a background sync reads: from the day before the last sync that worked
     * (that day was still under way then; one more for steps a watch uploads late) to today, at
     * least today and yesterday. Everything ([DAYS]) when there's no last sync; opening rpg
     * always reads everything, which catches up on anything newly allowed.
     */
    private fun days(ctx: Context, today: LocalDate): Int {
        val last = Prefs.lastSync(ctx).second?.let { runCatching { LocalDate.parse(it) }.getOrNull() } ?: return DAYS
        return (ChronoUnit.DAYS.between(last, today) + 2).coerceIn(2L, DAYS.toLong()).toInt()
    }

    /**
     * Returns how many banners it queued. Does nothing without any access, or within
     * [MIN_GAP_MS] of the last sync (the battery and places are still checked).
     */
    suspend fun run(ctx: Context): Int = lock.withLock {
        withContext(Dispatchers.IO) {
            Battery.sample(ctx)
            Places.check(ctx)
        }
        val wall = System.currentTimeMillis()
        val since = wall - Prefs.lastSync(ctx).first
        if (since in 0 until MIN_GAP_MS) {
            Log.i(TAG, "background sync skipped: the last was ${since / 1000} s ago")
            return 0
        }
        val ta = SystemClock.elapsedRealtime()
        if (!anything(ctx)) return 0
        val checked = SystemClock.elapsedRealtime() - ta
        val today = LocalDate.now(ZoneId.systemDefault())
        val days = days(ctx, today)
        val t0 = SystemClock.elapsedRealtime()
        val timing = linkedMapOf("check" to checked)
        val data = collect(ctx, days, timing)
        val t1 = SystemClock.elapsedRealtime()
        val json = data.toString()
        val report = JSONObject(withContext(Dispatchers.IO) { Native.recordDays(Native.home(ctx), json) })
        val t2 = SystemClock.elapsedRealtime()
        if (report.has("error")) throw IllegalStateException(report.getString("error"))
        Prefs.setLastSync(ctx, wall, today.toString())
        Notifications.showQuest(ctx, report.optJSONObject("active"))
        val banners = banners(report)
        Prefs.enqueue(ctx, banners)
        report.optJSONArray("unlocks")?.let { u ->
            if (u.length() > 0) Prefs.setLastAchievement(ctx, u.getJSONObject(u.length() - 1).optString("title"))
        }
        Log.i(
            TAG,
            "background sync: ${report.optInt("new_days")} new days, ${banners.size} banners; " +
                "read $days days in ${t1 - t0} ms (${json.length / 1024} KB: " +
                timing.entries.joinToString { "${it.key} ${it.value}" } + "), engine ${t2 - t1} ms",
        )
        banners.size
    }

    /** Finished quests, every unlock, the highest level reached, Well Rested, then a quest offer, from a `SyncReport`. */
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
        if (report.optBoolean("newly_rested")) {
            val m = report.optDouble("well_rested", 1.25)
            out += Banner("gold", "Well Rested", "A good night: ×${if (m % 1.0 == 0.0) m.toLong().toString() else m.toString()} exp today.", 0, "", volume)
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
