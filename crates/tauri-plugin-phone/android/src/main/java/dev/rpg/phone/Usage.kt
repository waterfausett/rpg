package dev.rpg.phone

import android.app.AppOpsManager
import android.app.usage.UsageEvents
import android.app.usage.UsageStatsManager
import android.content.Context
import android.content.Intent
import android.content.pm.ApplicationInfo
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Process
import android.provider.Settings
import java.time.Instant
import java.time.LocalDate
import java.time.ZoneId
import java.util.TreeMap
import org.json.JSONArray
import org.json.JSONObject

/**
 * Screen time from usage stats ("Usage access", a special permission the user turns on in
 * Settings). Per local day: unlocks, and for each app used (the home screen and system UI not
 * counted) its time in the foreground, first and last use, and declared category. rpg-mobile
 * applies the player's ignore list and category overrides and stores only the day's totals.
 */
object Usage {
    /** Usage history goes back about a week; one more day than that shows where it starts. */
    const val DAYS = 10

    @Suppress("DEPRECATION") // Both checks are deprecated in newer SDKs, and still the way to ask.
    fun allowed(ctx: Context): Boolean {
        val ops = ctx.getSystemService(AppOpsManager::class.java)
        val mode = if (Build.VERSION.SDK_INT >= 29) {
            ops.unsafeCheckOpNoThrow(AppOpsManager.OPSTR_GET_USAGE_STATS, Process.myUid(), ctx.packageName)
        } else {
            ops.checkOpNoThrow(AppOpsManager.OPSTR_GET_USAGE_STATS, Process.myUid(), ctx.packageName)
        }
        return mode == AppOpsManager.MODE_ALLOWED
    }

    /** The "Usage access" screen, opened on this app where Android supports that. */
    fun settingsIntent(ctx: Context): Intent {
        val direct = Intent(Settings.ACTION_USAGE_ACCESS_SETTINGS, Uri.parse("package:${ctx.packageName}"))
        return if (direct.resolveActivity(ctx.packageManager) != null) direct else Intent(Settings.ACTION_USAGE_ACCESS_SETTINGS)
    }

    private class Day {
        val apps = HashMap<String, App>()
        var unlocks = 0L
    }

    private class App(val first: Long) {
        var ms = 0L
        var last = first
    }

    /** Waking hours, for breaks and for how long the phone was off: 07:00 to 23:00. */
    private const val WAKE_FROM = 7L
    private const val WAKE_TO = 23L
    /** A day's first pickup counts from 4 am, so a late night doesn't count as the morning. */
    private const val MORNING_FROM = 4L
    /** A day the phone spent this long switched off (in waking hours) isn't recorded. */
    private const val MAX_OFF_MINUTES = 180L
    /** Breaks shorter than this aren't sent. */
    private const val MIN_BREAK_MINUTES = 60L

    /**
     * One pass over the usage history, as `{screen, breaks, mornings}`:
     *
     * - `screen`: one entry per day the history fully covers, plus today (still growing),
     *   oldest first: `{date, offsetSeconds, unlocks?, apps: [{id, category, millis, firstUse,
     *   lastUse}]}`, first and last use in hours after local midnight. A day only counts as
     *   covered when the history has something from before it, so a day the history starts
     *   halfway through isn't recorded as a quiet one; nor is a day the phone spent three
     *   waking hours or more switched off (or dead).
     * - `breaks`: stretches of an hour or more with the screen off, counting waking hours only,
     *   that have ended: `{date, offsetSeconds, startMillis, endMillis, minutes}`. A stretch
     *   the phone was switched off for isn't a break.
     * - `mornings`: each day's first screen-on after 4 am: `{date, offsetSeconds, atMillis,
     *   firstPickup}`. Left out for a morning the phone was off.
     */
    fun scan(ctx: Context, days: Int = DAYS): JSONObject {
        val zone = ZoneId.systemDefault()
        val today = LocalDate.now(zone)
        val start = today.minusDays(days.toLong()).atStartOfDay(zone).toInstant().toEpochMilli()
        val now = System.currentTimeMillis()
        val usm = ctx.getSystemService(UsageStatsManager::class.java)
        val events = usm.queryEvents(start, now)
        val skip = setOfNotNull(launcher(ctx), "com.android.systemui")
        val byDay = TreeMap<LocalDate, Day>()
        fun day(t: Long) = byDay.getOrPut(Instant.ofEpochMilli(t).atZone(zone).toLocalDate()) { Day() }

        /** Adds `[from, to)` in [pkg] to each local day it covers. */
        fun addSpan(pkg: String, from: Long, to: Long) {
            if (to <= from || pkg in skip) return
            var t = from
            while (t < to) {
                val date = Instant.ofEpochMilli(t).atZone(zone).toLocalDate()
                val dayEnd = date.plusDays(1).atStartOfDay(zone).toInstant().toEpochMilli()
                val end = minOf(to, dayEnd)
                val app = day(t).apps.getOrPut(pkg) { App(t) }
                app.ms += end - t
                app.last = end
                t = end
            }
        }

        var earliest: Long? = null
        var current: String? = null
        var since = 0L
        fun close(t: Long) {
            current?.let { addSpan(it, since, t) }
            current = null
        }
        // Switched off (or dead): from the shutdown, or the last thing seen, to the startup.
        val off = mutableListOf<LongArray>()
        var lastT = start
        var shutdownAt: Long? = null
        var screenOffAt: Long? = null
        val candidateBreaks = mutableListOf<LongArray>()
        val pickups = TreeMap<LocalDate, Long>()
        fun pickedUp(t: Long) {
            val local = Instant.ofEpochMilli(t).atZone(zone)
            if (local.hour >= MORNING_FROM) pickups.putIfAbsent(local.toLocalDate(), t)
        }
        val e = UsageEvents.Event()
        while (events.getNextEvent(e)) {
            val t = e.timeStamp
            if (earliest == null) earliest = t
            when (e.eventType) {
                SCREEN_NON_INTERACTIVE -> screenOffAt = screenOffAt ?: t
                SCREEN_INTERACTIVE -> {
                    screenOffAt?.let { candidateBreaks += longArrayOf(it, t) }
                    screenOffAt = null
                    pickedUp(t)
                }
                DEVICE_SHUTDOWN -> shutdownAt = t
                DEVICE_STARTUP -> {
                    off += longArrayOf(shutdownAt ?: lastT, t)
                    shutdownAt = null
                    screenOffAt = null // Not a break: the phone was off.
                }
            }
            @Suppress("DEPRECATION")
            when (e.eventType) {
                UsageEvents.Event.MOVE_TO_FOREGROUND -> { // ACTIVITY_RESUMED
                    if (current != e.packageName) {
                        close(t)
                        current = e.packageName
                        since = t
                    }
                }
                UsageEvents.Event.MOVE_TO_BACKGROUND -> if (current == e.packageName) close(t) // ACTIVITY_PAUSED
                SCREEN_NON_INTERACTIVE, KEYGUARD_SHOWN, DEVICE_SHUTDOWN -> close(t)
                KEYGUARD_HIDDEN -> {
                    day(t).unlocks++
                    pickedUp(t)
                }
            }
            lastT = t
        }
        close(now) // Whatever is on screen now (this app, usually) counts up to now.

        fun offset(t: Long) = zone.rules.getOffset(Instant.ofEpochMilli(t)).totalSeconds
        /** Minutes of `[from, to)` inside waking hours, over every day it spans. */
        fun wakingMinutes(from: Long, to: Long): Long {
            var total = 0L
            var d = Instant.ofEpochMilli(from).atZone(zone).toLocalDate()
            val last = Instant.ofEpochMilli(to).atZone(zone).toLocalDate()
            while (!d.isAfter(last)) {
                val a = d.atStartOfDay(zone).plusHours(WAKE_FROM).toInstant().toEpochMilli()
                val b = d.atStartOfDay(zone).plusHours(WAKE_TO).toInstant().toEpochMilli()
                total += maxOf(0L, minOf(to, b) - maxOf(from, a))
                d = d.plusDays(1)
            }
            return total / 60_000
        }
        fun offDuring(from: Long, to: Long) = off.any { it[0] < to && it[1] > from }

        val breaks = JSONArray()
        for ((from, to) in candidateBreaks.map { it[0] to it[1] }) {
            if (offDuring(from, to)) continue
            val minutes = wakingMinutes(from, to)
            if (minutes < MIN_BREAK_MINUTES) continue
            breaks.put(
                JSONObject()
                    .put("date", Instant.ofEpochMilli(to).atZone(zone).toLocalDate().toString())
                    .put("offsetSeconds", offset(to))
                    .put("startMillis", from)
                    .put("endMillis", to)
                    .put("minutes", minutes),
            )
        }

        val mornings = JSONArray()
        for ((date, at) in pickups) {
            val from = date.atStartOfDay(zone).plusHours(MORNING_FROM).toInstant().toEpochMilli()
            if (earliest == null || earliest!! >= from || offDuring(from, at)) continue
            mornings.put(
                JSONObject()
                    .put("date", date.toString())
                    .put("offsetSeconds", offset(at))
                    .put("atMillis", at)
                    .put("firstPickup", hours(at, date.atStartOfDay(zone).toInstant().toEpochMilli())),
            )
        }

        val out = JSONArray()
        val categoryOf = HashMap<String, String>()
        var d = today.minusDays(days.toLong())
        while (!d.isAfter(today)) {
            val dayStart = d.atStartOfDay(zone).toInstant().toEpochMilli()
            val dayEnd = d.plusDays(1).atStartOfDay(zone).toInstant().toEpochMilli()
            val covered = earliest != null && earliest!! < dayStart
            val offMinutes = off.sumOf { wakingMinutes(maxOf(it[0], dayStart), minOf(it[1], dayEnd).coerceAtLeast(maxOf(it[0], dayStart))) }
            if (d == today || covered && offMinutes < MAX_OFF_MINUTES) {
                val day = byDay[d] ?: Day()
                val o = JSONObject()
                    .put("date", d.toString())
                    .put("offsetSeconds", zone.rules.getOffset(Instant.ofEpochMilli(dayStart)).totalSeconds)
                // Android 9+ reports unlocks; none at all on a day of use means no lock screen.
                if (Build.VERSION.SDK_INT >= 28 && (day.unlocks > 0 || day.apps.isEmpty())) o.put("unlocks", day.unlocks)
                val apps = JSONArray()
                for ((pkg, app) in day.apps) {
                    apps.put(
                        JSONObject()
                            .put("id", pkg)
                            .put("category", categoryOf.getOrPut(pkg) { category(ctx, pkg) })
                            .put("millis", app.ms)
                            .put("firstUse", hours(app.first, dayStart))
                            .put("lastUse", hours(app.last, dayStart)),
                    )
                }
                out.put(o.put("apps", apps))
            }
            d = d.plusDays(1)
        }
        return JSONObject().put("screen", out).put("breaks", breaks).put("mornings", mornings)
    }

    /**
     * Apps used in the last week, most used first, for the settings screen:
     * `[{id, label, category, minutes}]`. The home screen and system UI are left out, as in
     * [daily].
     */
    fun recentApps(ctx: Context): JSONArray {
        val now = System.currentTimeMillis()
        val usm = ctx.getSystemService(UsageStatsManager::class.java)
        val stats = usm.queryAndAggregateUsageStats(now - 7L * 24 * 3600 * 1000, now)
        val skip = setOfNotNull(launcher(ctx), "com.android.systemui")
        val pm = ctx.packageManager
        // An ArrayMap underneath: its entry set can't be sorted directly.
        val used = stats.keys.map { it to stats[it]!!.totalTimeInForeground / 60_000 }
            .filter { (pkg, min) -> min >= 1 && pkg !in skip }
            .sortedByDescending { it.second }
        val out = JSONArray()
        for ((pkg, min) in used) {
            val label = try {
                pm.getApplicationLabel(pm.getApplicationInfo(pkg, 0)).toString()
            } catch (e: PackageManager.NameNotFoundException) {
                pkg
            }
            out.put(JSONObject().put("id", pkg).put("label", label).put("category", category(ctx, pkg)).put("minutes", min))
        }
        return out
    }

    // UsageEvents.Event constants added in Android 9 and 10, by value so they compile against
    // any SDK and simply never occur on older phones.
    private const val SCREEN_INTERACTIVE = 15
    private const val SCREEN_NON_INTERACTIVE = 16
    private const val KEYGUARD_SHOWN = 17
    private const val KEYGUARD_HIDDEN = 18
    private const val DEVICE_SHUTDOWN = 26
    private const val DEVICE_STARTUP = 27

    /** Hours after local midnight, to the minute. */
    private fun hours(t: Long, dayStart: Long): Double = Math.round((t - dayStart) / 60_000.0) / 60.0

    private fun launcher(ctx: Context): String? {
        val home = Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_HOME)
        return ctx.packageManager.resolveActivity(home, PackageManager.MATCH_DEFAULT_ONLY)?.activityInfo?.packageName
    }

    /** The category an app declares, or `other`. */
    private fun category(ctx: Context, pkg: String): String {
        val info = try {
            ctx.packageManager.getApplicationInfo(pkg, 0)
        } catch (e: PackageManager.NameNotFoundException) {
            return "other"
        }
        return when (info.category) {
            ApplicationInfo.CATEGORY_GAME -> "game"
            ApplicationInfo.CATEGORY_AUDIO -> "audio"
            ApplicationInfo.CATEGORY_VIDEO -> "video"
            ApplicationInfo.CATEGORY_IMAGE -> "image"
            ApplicationInfo.CATEGORY_SOCIAL -> "social"
            ApplicationInfo.CATEGORY_NEWS -> "news"
            ApplicationInfo.CATEGORY_MAPS -> "maps"
            ApplicationInfo.CATEGORY_PRODUCTIVITY -> "productivity"
            8 -> "accessibility" // CATEGORY_ACCESSIBILITY, Android 12+
            else -> "other"
        }
    }
}
