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
