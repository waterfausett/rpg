package dev.rpg.phone

import android.content.Context
import android.util.Log
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import org.json.JSONObject

/** Background sync: read Health Connect, record finished days, queue their banners. */
object Sync {
    private const val TAG = "rpg"
    private const val DAYS = 30
    private val lock = Mutex()

    /** Returns how many banners it queued. Does nothing without step access. */
    suspend fun run(ctx: Context): Int = lock.withLock {
        if (!Health.available(ctx)) return 0
        if (!Health.granted(ctx).contains(Health.READ)) return 0
        val steps = Health.dailySteps(ctx, DAYS)
        val report = JSONObject(withContext(Dispatchers.IO) { Native.recordDays(Native.home(ctx), steps.toString()) })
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
