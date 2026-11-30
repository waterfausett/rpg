package dev.rpg.phone

import android.content.Context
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
        Usage.allowed(ctx) || Calls.allowed(ctx) || Health.available(ctx) && Health.granted(ctx).contains(Health.READ)

    /**
     * Steps, screen time and calls for the last [days] days, from whatever access is granted,
     * as the JSON rpg-mobile's `DailyData` expects: `{today, steps, screen, calls}`.
     */
    suspend fun collect(ctx: Context, days: Int): JSONObject {
        val out = JSONObject().put("today", LocalDate.now(ZoneId.systemDefault()).toString())
        if (Health.available(ctx) && Health.granted(ctx).contains(Health.READ)) {
            out.put("steps", Health.dailySteps(ctx, days))
        }
        withContext(Dispatchers.IO) {
            if (Usage.allowed(ctx)) out.put("screen", Usage.daily(ctx))
            if (Calls.allowed(ctx)) out.put("calls", Calls.daily(ctx, days))
        }
        return out
    }

    /** Returns how many banners it queued. Does nothing without any access. */
    suspend fun run(ctx: Context): Int = lock.withLock {
        if (!anything(ctx)) return 0
        val data = collect(ctx, DAYS)
        val report = JSONObject(withContext(Dispatchers.IO) { Native.recordDays(Native.home(ctx), data.toString()) })
        if (report.has("error")) throw IllegalStateException(report.getString("error"))
        val banners = banners(report)
        Prefs.enqueue(ctx, banners)
        Log.i(TAG, "background sync: ${report.optInt("new_days")} new days, ${banners.size} banners")
        banners.size
    }

    /** Every unlock, then the highest level reached, from a `SyncReport`. */
    fun banners(report: JSONObject): List<Banner> {
        val out = mutableListOf<Banner>()
        val unlocks = report.optJSONArray("unlocks")
        for (i in 0 until (unlocks?.length() ?: 0)) {
            val u = unlocks!!.getJSONObject(i)
            out += Banner(u.optString("tier"), u.optString("title"), u.optString("text"), u.optLong("xp"))
        }
        val levels = report.optJSONArray("level_ups")
        if (levels != null && levels.length() > 0) {
            out += Banner("level up", "Level ${levels.getInt(levels.length() - 1)}", "", 0)
        }
        return out
    }
}
