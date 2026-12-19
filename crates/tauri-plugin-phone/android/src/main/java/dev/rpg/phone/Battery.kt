package dev.rpg.phone

import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.os.BatteryManager
import androidx.work.Constraints
import androidx.work.CoroutineWorker
import androidx.work.ExistingWorkPolicy
import androidx.work.OneTimeWorkRequestBuilder
import androidx.work.WorkManager
import androidx.work.WorkerParameters
import java.time.LocalDate
import java.time.ZoneId
import org.json.JSONArray
import org.json.JSONObject

/**
 * The battery, by local day: its lowest and highest charge, and how often it was plugged in.
 * Android keeps no battery history for apps, so rpg samples it: at every sync and check, when
 * charging starts (a job that waits for the charger), and on plugging in and out while
 * "Always on" runs. No permission needed.
 */
object Battery {
    private const val KEEP_DAYS = 35L
    private const val CHARGE_WATCH = "rpg-charging"

    private fun prefs(ctx: Context) = ctx.getSharedPreferences("rpg_battery", Context.MODE_PRIVATE)

    /** Something was sampled, so there are days to read. */
    fun tracking(ctx: Context): Boolean = prefs(ctx).contains("days")

    /** Reads the battery now and folds it into today's entry. */
    @Synchronized
    fun sample(ctx: Context) {
        val app = ctx.applicationContext
        val i = runCatching { app.registerReceiver(null, IntentFilter(Intent.ACTION_BATTERY_CHANGED)) }.getOrNull() ?: return
        val level = i.getIntExtra(BatteryManager.EXTRA_LEVEL, -1)
        val scale = i.getIntExtra(BatteryManager.EXTRA_SCALE, -1)
        if (level < 0 || scale <= 0) return
        val pct = level * 100 / scale
        val plugged = i.getIntExtra(BatteryManager.EXTRA_PLUGGED, 0) != 0
        val now = System.currentTimeMillis()
        val zone = ZoneId.systemDefault()
        val today = LocalDate.now(zone)
        val prefs = prefs(app)
        val days = JSONObject(prefs.getString("days", "{}") ?: "{}")
        val d = days.optJSONObject(today.toString()) ?: JSONObject().put("min", pct).put("max", pct).put("charges", 0).put("first", now)
        d.put("min", minOf(d.getInt("min"), pct)).put("max", maxOf(d.getInt("max"), pct)).put("last", now)
        // A charge starts when it's seen plugged in after being seen unplugged.
        if (plugged && prefs.contains("plugged") && !prefs.getBoolean("plugged", false)) d.put("charges", d.getInt("charges") + 1)
        days.put(today.toString(), d)
        val cutoff = today.minusDays(KEEP_DAYS).toString()
        for (k in days.keys().asSequence().toList()) if (k < cutoff) days.remove(k)
        prefs.edit().putString("days", days.toString()).putBoolean("plugged", plugged).apply()
        if (!plugged) watchCharging(app)
    }

    /** Runs [ChargeWorker] once the charger is plugged in, so short top-ups count. */
    private fun watchCharging(ctx: Context) {
        runCatching {
            WorkManager.getInstance(ctx).enqueueUniqueWork(
                CHARGE_WATCH,
                ExistingWorkPolicy.KEEP,
                OneTimeWorkRequestBuilder<ChargeWorker>().setConstraints(Constraints.Builder().setRequiresCharging(true).build()).build(),
            )
        }
    }

    /**
     * The last [days] local days with samples, oldest first: `[{date, offsetSeconds, min, max,
     * charges, hours}]`, `hours` being how much of the day the samples span.
     */
    fun days(ctx: Context, days: Int): JSONArray {
        val zone = ZoneId.systemDefault()
        val first = LocalDate.now(zone).minusDays((days.coerceAtLeast(1) - 1).toLong()).toString()
        val all = JSONObject(prefs(ctx).getString("days", "{}") ?: "{}")
        val out = JSONArray()
        for (k in all.keys().asSequence().filter { it >= first }.sorted()) {
            val d = all.getJSONObject(k)
            val noon = LocalDate.parse(k).atTime(12, 0).atZone(zone)
            out.put(
                JSONObject()
                    .put("date", k)
                    .put("offsetSeconds", noon.offset.totalSeconds)
                    .put("min", d.getInt("min"))
                    .put("max", d.getInt("max"))
                    .put("charges", d.getInt("charges"))
                    .put("hours", (d.getLong("last") - d.getLong("first")) / 3_600_000.0),
            )
        }
        return out
    }
}

/** Charging started: sample it. */
class ChargeWorker(ctx: Context, params: WorkerParameters) : CoroutineWorker(ctx, params) {
    override suspend fun doWork(): Result {
        Battery.sample(applicationContext)
        return Result.success()
    }
}
