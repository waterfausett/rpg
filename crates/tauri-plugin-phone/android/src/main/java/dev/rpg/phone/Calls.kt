package dev.rpg.phone

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import android.provider.CallLog
import androidx.core.content.ContextCompat
import java.time.Instant
import java.time.LocalDate
import java.time.ZoneId
import org.json.JSONArray
import org.json.JSONObject

/**
 * Call time from the call log: per local day, calls that connected (either way), their total
 * length and missed calls. Only counts and durations are read, never numbers or names.
 * Calls made inside apps (WhatsApp, Discord, ...) aren't in the call log.
 */
object Calls {
    fun allowed(ctx: Context): Boolean =
        ContextCompat.checkSelfPermission(ctx, Manifest.permission.READ_CALL_LOG) == PackageManager.PERMISSION_GRANTED

    private class Day {
        var calls = 0L
        var seconds = 0L
        var missed = 0L
    }

    /**
     * Each call that connected in the last [days], oldest first: `{id, date, offsetSeconds,
     * endMillis, seconds, direction}`, dated when it ended. Only the row id and timing.
     */
    fun recent(ctx: Context, days: Int): JSONArray {
        val zone = ZoneId.systemDefault()
        val start = LocalDate.now(zone).minusDays(days.coerceAtLeast(1).toLong()).atStartOfDay(zone).toInstant().toEpochMilli()
        val out = JSONArray()
        ctx.contentResolver.query(
            CallLog.Calls.CONTENT_URI,
            arrayOf(CallLog.Calls._ID, CallLog.Calls.TYPE, CallLog.Calls.DATE, CallLog.Calls.DURATION),
            "${CallLog.Calls.DATE} >= ? AND ${CallLog.Calls.DURATION} > 0 AND ${CallLog.Calls.TYPE} IN (?, ?)",
            arrayOf(start.toString(), CallLog.Calls.INCOMING_TYPE.toString(), CallLog.Calls.OUTGOING_TYPE.toString()),
            "${CallLog.Calls.DATE} ASC",
        )?.use { c ->
            while (c.moveToNext()) {
                val seconds = c.getLong(3)
                val end = c.getLong(2) + seconds * 1000
                out.put(
                    JSONObject()
                        .put("id", c.getLong(0).toString())
                        .put("date", Instant.ofEpochMilli(end).atZone(zone).toLocalDate().toString())
                        .put("offsetSeconds", zone.rules.getOffset(Instant.ofEpochMilli(end)).totalSeconds)
                        .put("endMillis", end)
                        .put("seconds", seconds)
                        .put("direction", if (c.getInt(1) == CallLog.Calls.INCOMING_TYPE) "incoming" else "outgoing"),
                )
            }
        }
        return out
    }

    /**
     * Every day of the last [days], today included, oldest first, days without calls too:
     * `{date, offsetSeconds, calls, callMinutes, missed}`.
     */
    fun daily(ctx: Context, days: Int): JSONArray {
        val zone = ZoneId.systemDefault()
        val today = LocalDate.now(zone)
        val first = today.minusDays((days.coerceAtLeast(1) - 1).toLong())
        val start = first.atStartOfDay(zone).toInstant().toEpochMilli()
        val byDay = HashMap<LocalDate, Day>()
        ctx.contentResolver.query(
            CallLog.Calls.CONTENT_URI,
            arrayOf(CallLog.Calls.TYPE, CallLog.Calls.DATE, CallLog.Calls.DURATION),
            "${CallLog.Calls.DATE} >= ?",
            arrayOf(start.toString()),
            null,
        )?.use { c ->
            while (c.moveToNext()) {
                val type = c.getInt(0)
                val date = Instant.ofEpochMilli(c.getLong(1)).atZone(zone).toLocalDate()
                val seconds = c.getLong(2)
                val d = byDay.getOrPut(date) { Day() }
                when (type) {
                    CallLog.Calls.INCOMING_TYPE, CallLog.Calls.OUTGOING_TYPE -> if (seconds > 0) {
                        d.calls++
                        d.seconds += seconds
                    }
                    CallLog.Calls.MISSED_TYPE -> d.missed++
                }
            }
        }
        val out = JSONArray()
        var d = first
        while (!d.isAfter(today)) {
            val day = byDay[d] ?: Day()
            out.put(
                JSONObject()
                    .put("date", d.toString())
                    .put("offsetSeconds", zone.rules.getOffset(d.atStartOfDay(zone).toInstant()).totalSeconds)
                    .put("calls", day.calls)
                    .put("callMinutes", Math.round(day.seconds / 60.0))
                    .put("missed", day.missed),
            )
            d = d.plusDays(1)
        }
        return out
    }
}
