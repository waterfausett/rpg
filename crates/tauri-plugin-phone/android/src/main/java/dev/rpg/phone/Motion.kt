package dev.rpg.phone

import android.Manifest
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.os.SystemClock
import android.util.Log
import androidx.core.content.ContextCompat
import com.google.android.gms.location.ActivityRecognition
import com.google.android.gms.location.ActivityTransition
import com.google.android.gms.location.ActivityTransitionRequest
import com.google.android.gms.location.ActivityTransitionResult
import com.google.android.gms.location.DetectedActivity
import java.time.Instant
import java.time.LocalDate
import java.time.ZoneId
import org.json.JSONArray
import org.json.JSONObject

/**
 * Walks, runs, rides and drives, from Android's activity recognition (Google Play services):
 * it tells rpg when the phone starts and stops each, even while rpg is closed. A stretch keeps
 * only its kind and timing, never where.
 */
object Motion {
    private val TYPES = mapOf(
        DetectedActivity.WALKING to "walking",
        DetectedActivity.RUNNING to "running",
        DetectedActivity.ON_BICYCLE to "cycling",
        DetectedActivity.IN_VEHICLE to "driving",
    )

    private const val KEEP_DAYS = 35L
    /** The same again within this long is one stretch (a stop at a crossing, a red light). */
    private const val REJOIN_MS = 3 * 60_000L

    private fun prefs(ctx: Context) = ctx.getSharedPreferences("rpg_motion", Context.MODE_PRIVATE)

    /** Android 10+ asks for "Physical activity"; before that Play services' permission is granted at install. */
    fun allowed(ctx: Context): Boolean =
        Build.VERSION.SDK_INT < 29 ||
            ContextCompat.checkSelfPermission(ctx, Manifest.permission.ACTIVITY_RECOGNITION) == PackageManager.PERMISSION_GRANTED

    /** Something was recorded or is under way, so there may be stretches to read. */
    fun tracking(ctx: Context): Boolean = prefs(ctx).contains("log") || prefs(ctx).contains("open")

    private fun pending(ctx: Context): PendingIntent {
        // Mutable: Play services adds the transitions to it. Explicit, so that's allowed.
        val flags = PendingIntent.FLAG_UPDATE_CURRENT or (if (Build.VERSION.SDK_INT >= 31) PendingIntent.FLAG_MUTABLE else 0)
        return PendingIntent.getBroadcast(ctx, 1, Intent(ctx, MotionReceiver::class.java), flags)
    }

    /** Asks for start and stop of each kind (kept until a reboot or an update; asked again on both). */
    @android.annotation.SuppressLint("MissingPermission")
    fun watch(ctx: Context) {
        if (!allowed(ctx)) return
        val transitions = TYPES.keys.flatMap { type ->
            listOf(ActivityTransition.ACTIVITY_TRANSITION_ENTER, ActivityTransition.ACTIVITY_TRANSITION_EXIT).map {
                ActivityTransition.Builder().setActivityType(type).setActivityTransition(it).build()
            }
        }
        runCatching {
            ActivityRecognition.getClient(ctx)
                .requestActivityTransitionUpdates(ActivityTransitionRequest(transitions), pending(ctx))
                .addOnFailureListener { Log.w("rpg", "motion watch: ${it.message}") }
        }.onFailure { Log.w("rpg", "motion watch: ${it.message}") }
    }

    /** Play services' answer: each start and stop, at the time it happened. */
    fun handle(ctx: Context, intent: Intent) {
        val result = ActivityTransitionResult.extractResult(intent) ?: return
        val wallNow = System.currentTimeMillis()
        val bootNow = SystemClock.elapsedRealtimeNanos()
        for (e in result.transitionEvents) {
            val type = TYPES[e.activityType] ?: continue
            val at = wallNow - (bootNow - e.elapsedRealTimeNanos) / 1_000_000
            transition(ctx, type, e.transitionType == ActivityTransition.ACTIVITY_TRANSITION_ENTER, at)
        }
    }

    /** [type] started ([enter]) or stopped at [at]. Starting one ends whatever else was under way. */
    @Synchronized
    fun transition(ctx: Context, type: String, enter: Boolean, at: Long) {
        val prefs = prefs(ctx)
        val open = prefs.getString("open", null)?.let { JSONObject(it) }
        val log = JSONArray(prefs.getString("log", "[]") ?: "[]")
        val edit = prefs.edit()
        if (open != null && (enter || open.getString("type") == type)) {
            val start = open.getLong("start")
            if (at - start >= 60_000) log.put(JSONObject().put("type", open.getString("type")).put("start", start).put("end", at))
            Log.i("rpg", "stopped ${open.getString("type")} after ${(at - start) / 60_000} min")
            edit.remove("open")
        }
        if (enter) {
            var start = at
            val last = if (log.length() > 0) log.getJSONObject(log.length() - 1) else null
            if (last != null && last.getString("type") == type && at - last.getLong("end") <= REJOIN_MS) {
                start = last.getLong("start")
                log.remove(log.length() - 1)
            }
            edit.putString("open", JSONObject().put("type", type).put("start", start).toString())
            Log.i("rpg", "started $type")
        }
        val cutoff = at - KEEP_DAYS * 86_400_000L
        val kept = JSONArray()
        for (i in 0 until log.length()) log.getJSONObject(i).takeIf { it.getLong("end") >= cutoff }?.let { kept.put(it) }
        edit.putString("log", kept.toString()).apply()
    }

    /**
     * Stretches that ended in the last [days] local days, oldest first: `[{id, date,
     * offsetSeconds, startMillis, endMillis, minutes, motion}]`, dated the day each ended.
     */
    fun moves(ctx: Context, days: Int): JSONArray {
        val zone = ZoneId.systemDefault()
        val first = LocalDate.now(zone).minusDays((days.coerceAtLeast(1) - 1).toLong())
        val from = first.atStartOfDay(zone).toInstant().toEpochMilli()
        val log = JSONArray(prefs(ctx).getString("log", "[]") ?: "[]")
        val out = JSONArray()
        val items = (0 until log.length()).map { log.getJSONObject(it) }.filter { it.getLong("end") >= from }.sortedBy { it.getLong("end") }
        for (m in items) {
            val end = Instant.ofEpochMilli(m.getLong("end"))
            val type = m.getString("type")
            out.put(
                JSONObject()
                    .put("id", "$type-${m.getLong("start")}")
                    .put("date", end.atZone(zone).toLocalDate().toString())
                    .put("offsetSeconds", zone.rules.getOffset(end).totalSeconds)
                    .put("startMillis", m.getLong("start"))
                    .put("endMillis", m.getLong("end"))
                    .put("minutes", (m.getLong("end") - m.getLong("start")) / 60_000)
                    .put("motion", type),
            )
        }
        return out
    }
}

/** Starts and stops from Play services (see [Motion.watch]), also while rpg isn't running. */
class MotionReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        runCatching { Motion.handle(context.applicationContext, intent) }
    }
}

/**
 * Debug builds only (declared in `src/debug/AndroidManifest.xml`): feeds a start or stop, as
 * Play services would, for testing on an emulator:
 * `adb shell am broadcast -n dev.rpg.mobile/dev.rpg.phone.DebugMotionReceiver --es type walking --ez enter true --ei ago 30`
 * (`ago`: minutes before now).
 */
class DebugMotionReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (!Health.debuggable(context)) return
        val type = intent.getStringExtra("type") ?: return
        val at = System.currentTimeMillis() - intent.getIntExtra("ago", 0) * 60_000L
        Motion.transition(context.applicationContext, type, intent.getBooleanExtra("enter", true), at)
    }
}
