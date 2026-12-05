package dev.rpg.phone

import android.content.Context
import android.content.pm.ApplicationInfo
import androidx.health.connect.client.HealthConnectClient
import androidx.health.connect.client.HealthConnectFeatures
import androidx.health.connect.client.permission.HealthPermission
import androidx.health.connect.client.records.DistanceRecord
import androidx.health.connect.client.records.ExerciseSessionRecord
import androidx.health.connect.client.records.SleepSessionRecord
import androidx.health.connect.client.records.StepsRecord
import androidx.health.connect.client.records.metadata.Metadata
import androidx.health.connect.client.request.AggregateGroupByPeriodRequest
import androidx.health.connect.client.request.ReadRecordsRequest
import androidx.health.connect.client.time.TimeRangeFilter
import java.time.Duration
import java.time.Instant
import java.time.LocalDate
import java.time.Period
import java.time.ZoneId
import org.json.JSONArray
import org.json.JSONObject

/** Health Connect access, shared by the plugin (app on screen) and background sync. */
object Health {
    val READ = HealthPermission.getReadPermission(StepsRecord::class)
    val WRITE = HealthPermission.getWritePermission(StepsRecord::class)
    private val WRITE_EXERCISE = HealthPermission.getWritePermission(ExerciseSessionRecord::class)
    private val WRITE_DISTANCE = HealthPermission.getWritePermission(DistanceRecord::class)
    val SLEEP = HealthPermission.getReadPermission(SleepSessionRecord::class)
    val EXERCISE = HealthPermission.getReadPermission(ExerciseSessionRecord::class)
    val DISTANCE = HealthPermission.getReadPermission(DistanceRecord::class)
    const val BACKGROUND = HealthPermission.PERMISSION_READ_HEALTH_DATA_IN_BACKGROUND

    fun available(ctx: Context): Boolean =
        HealthConnectClient.getSdkStatus(ctx) == HealthConnectClient.SDK_AVAILABLE

    fun client(ctx: Context): HealthConnectClient = HealthConnectClient.getOrCreate(ctx)

    fun debuggable(ctx: Context): Boolean =
        (ctx.applicationInfo.flags and ApplicationInfo.FLAG_DEBUGGABLE) != 0

    /** Whether this Health Connect version supports reading while the app isn't on screen. */
    fun backgroundSupported(ctx: Context): Boolean =
        client(ctx).features.getFeatureStatus(HealthConnectFeatures.FEATURE_READ_HEALTH_DATA_IN_BACKGROUND) ==
            HealthConnectFeatures.FEATURE_STATUS_AVAILABLE

    /** Running on the emulator (where the debug tools write test data). */
    fun emulator(): Boolean =
        android.os.Build.HARDWARE in setOf("ranchu", "goldfish") || android.os.Build.FINGERPRINT.contains("generic")

    /**
     * What rpg reads (steps, sleep, workouts and their distance), and write access in debug
     * builds on the emulator (test data). Not on a real phone: there it's useless, and newer
     * Health Connect versions close the request screen without asking.
     */
    fun dataPermissions(ctx: Context): Set<String> {
        val perms = mutableSetOf(READ, SLEEP, EXERCISE, DISTANCE)
        if (debuggable(ctx) && emulator()) perms += setOf(WRITE, WRITE_EXERCISE, WRITE_DISTANCE)
        return perms
    }

    /** Health Connect's own page of rpg's permissions (Android 14+), or its main settings. */
    fun settingsIntent(ctx: Context): android.content.Intent =
        if (android.os.Build.VERSION.SDK_INT >= 34) {
            android.content.Intent("android.health.connect.action.MANAGE_HEALTH_PERMISSIONS")
                .putExtra(android.content.Intent.EXTRA_PACKAGE_NAME, ctx.packageName)
        } else {
            android.content.Intent(androidx.health.connect.client.HealthConnectClient.ACTION_HEALTH_CONNECT_SETTINGS)
        }

    /**
     * The next request to make, given what's [granted]: the data permissions still missing, then
     * (once there's something to read) background reads where supported. Newer Health Connect
     * versions close their screen at once when the two kinds are asked for together. Empty when
     * there's nothing left to ask.
     */
    fun nextRequest(ctx: Context, granted: Set<String>): Set<String> {
        val missing = dataPermissions(ctx) - granted
        if (missing.isNotEmpty()) return missing
        if (backgroundSupported(ctx) && !granted.contains(BACKGROUND)) return setOf(BACKGROUND)
        return emptySet()
    }

    suspend fun granted(ctx: Context): Set<String> = client(ctx).permissionController.getGrantedPermissions()

    /**
     * Step totals for the last [days] local days, today included: `[{date, steps,
     * offsetSeconds}]`, oldest first. Days without steps are left out.
     */
    suspend fun dailySteps(ctx: Context, days: Int): JSONArray {
        val zone = ZoneId.systemDefault()
        val today = LocalDate.now(zone)
        val start = today.minusDays((days.coerceAtLeast(1) - 1).toLong()).atStartOfDay()
        val end = today.plusDays(1).atStartOfDay()
        val buckets = client(ctx).aggregateGroupByPeriod(
            AggregateGroupByPeriodRequest(
                metrics = setOf(StepsRecord.COUNT_TOTAL),
                timeRangeFilter = TimeRangeFilter.between(start, end),
                timeRangeSlicer = Period.ofDays(1),
            ),
        )
        val out = JSONArray()
        for (b in buckets) {
            val steps = b.result[StepsRecord.COUNT_TOTAL] ?: continue
            if (steps <= 0) continue
            out.put(
                JSONObject()
                    .put("date", b.startTime.toLocalDate().toString())
                    .put("steps", steps)
                    .put("offsetSeconds", zone.rules.getOffset(b.startTime.atZone(zone).toInstant()).totalSeconds),
            )
        }
        return out
    }

    private val ASLEEP = setOf(
        SleepSessionRecord.STAGE_TYPE_SLEEPING,
        SleepSessionRecord.STAGE_TYPE_LIGHT,
        SleepSessionRecord.STAGE_TYPE_DEEP,
        SleepSessionRecord.STAGE_TYPE_REM,
    )

    private fun hours(from: Instant, to: Instant): Double = Math.round(Duration.between(from, to).toMinutes().toDouble()) / 60.0

    /**
     * Each night's main sleep (the longest session ending that local day) for the last [days]
     * days, oldest first: `[{date, offsetSeconds, sleepMinutes, bedtime, wake, deepMinutes?,
     * remMinutes?}]`, dated the day it ended. `bedtime` is hours after the previous midnight
     * (00:30 is 24.5), `wake` hours after midnight. Sessions still going aren't written yet.
     */
    suspend fun dailySleep(ctx: Context, days: Int): JSONArray {
        val zone = ZoneId.systemDefault()
        val today = LocalDate.now(zone)
        val start = today.minusDays(days.coerceAtLeast(1).toLong()).atStartOfDay(zone).toInstant()
        val sessions = mutableListOf<SleepSessionRecord>()
        var page: String? = null
        do {
            val res = client(ctx).readRecords(
                ReadRecordsRequest(
                    SleepSessionRecord::class,
                    timeRangeFilter = TimeRangeFilter.after(start),
                    pageToken = page,
                ),
            )
            sessions += res.records
            page = res.pageToken
        } while (page != null)
        val main = sessions
            .groupBy { it.endTime.atZone(zone).toLocalDate() }
            .mapValues { (_, s) -> s.maxBy { Duration.between(it.startTime, it.endTime) } }
            .toSortedMap()
        val out = JSONArray()
        for ((date, s) in main) {
            val midnight = date.atStartOfDay(zone).toInstant()
            val prevMidnight = date.minusDays(1).atStartOfDay(zone).toInstant()
            val staged = s.stages.isNotEmpty()
            fun minutesOf(types: Set<Int>) =
                s.stages.filter { it.stage in types }.sumOf { Duration.between(it.startTime, it.endTime).toMinutes() }
            val asleep = if (staged) minutesOf(ASLEEP) else Duration.between(s.startTime, s.endTime).toMinutes()
            val o = JSONObject()
                .put("date", date.toString())
                .put("offsetSeconds", zone.rules.getOffset(midnight).totalSeconds)
                .put("sleepMinutes", asleep)
                .put("bedtime", hours(prevMidnight, s.startTime))
                .put("wake", hours(midnight, s.endTime))
            if (staged) {
                o.put("deepMinutes", minutesOf(setOf(SleepSessionRecord.STAGE_TYPE_DEEP)))
                o.put("remMinutes", minutesOf(setOf(SleepSessionRecord.STAGE_TYPE_REM)))
            }
            out.put(o)
        }
        return out
    }

    /** Workout types by Health Connect's exercise type; anything else is `other`. */
    private val WORKOUTS: Map<Int, String> = mapOf(
        ExerciseSessionRecord.EXERCISE_TYPE_RUNNING to "running",
        ExerciseSessionRecord.EXERCISE_TYPE_RUNNING_TREADMILL to "running",
        ExerciseSessionRecord.EXERCISE_TYPE_BIKING to "cycling",
        ExerciseSessionRecord.EXERCISE_TYPE_BIKING_STATIONARY to "cycling",
        ExerciseSessionRecord.EXERCISE_TYPE_WALKING to "walking",
        ExerciseSessionRecord.EXERCISE_TYPE_HIKING to "hiking",
        ExerciseSessionRecord.EXERCISE_TYPE_SWIMMING_POOL to "swimming",
        ExerciseSessionRecord.EXERCISE_TYPE_SWIMMING_OPEN_WATER to "swimming",
        ExerciseSessionRecord.EXERCISE_TYPE_STRENGTH_TRAINING to "strength",
        ExerciseSessionRecord.EXERCISE_TYPE_WEIGHTLIFTING to "strength",
        ExerciseSessionRecord.EXERCISE_TYPE_CALISTHENICS to "strength",
        ExerciseSessionRecord.EXERCISE_TYPE_YOGA to "yoga",
        ExerciseSessionRecord.EXERCISE_TYPE_PILATES to "pilates",
        ExerciseSessionRecord.EXERCISE_TYPE_STRETCHING to "stretching",
        ExerciseSessionRecord.EXERCISE_TYPE_DANCING to "dancing",
        ExerciseSessionRecord.EXERCISE_TYPE_ROWING to "rowing",
        ExerciseSessionRecord.EXERCISE_TYPE_ROWING_MACHINE to "rowing",
        ExerciseSessionRecord.EXERCISE_TYPE_ELLIPTICAL to "elliptical",
        ExerciseSessionRecord.EXERCISE_TYPE_HIGH_INTENSITY_INTERVAL_TRAINING to "hiit",
        ExerciseSessionRecord.EXERCISE_TYPE_STAIR_CLIMBING to "stairs",
        ExerciseSessionRecord.EXERCISE_TYPE_STAIR_CLIMBING_MACHINE to "stairs",
        ExerciseSessionRecord.EXERCISE_TYPE_ROCK_CLIMBING to "climbing",
        ExerciseSessionRecord.EXERCISE_TYPE_SKIING to "skiing",
        ExerciseSessionRecord.EXERCISE_TYPE_SNOWBOARDING to "snowboarding",
        ExerciseSessionRecord.EXERCISE_TYPE_MARTIAL_ARTS to "martial_arts",
        ExerciseSessionRecord.EXERCISE_TYPE_BOXING to "martial_arts",
        ExerciseSessionRecord.EXERCISE_TYPE_TENNIS to "racket",
        ExerciseSessionRecord.EXERCISE_TYPE_BADMINTON to "racket",
        ExerciseSessionRecord.EXERCISE_TYPE_SQUASH to "racket",
        ExerciseSessionRecord.EXERCISE_TYPE_TABLE_TENNIS to "racket",
        ExerciseSessionRecord.EXERCISE_TYPE_SOCCER to "team_sport",
        ExerciseSessionRecord.EXERCISE_TYPE_BASKETBALL to "team_sport",
        ExerciseSessionRecord.EXERCISE_TYPE_VOLLEYBALL to "team_sport",
        ExerciseSessionRecord.EXERCISE_TYPE_FOOTBALL_AMERICAN to "team_sport",
        ExerciseSessionRecord.EXERCISE_TYPE_GOLF to "golf",
    )

    /**
     * Workouts that ended in the last [days] local days, oldest first: `[{id, date,
     * offsetSeconds, startMillis, endMillis, minutes, workout, distanceMeters?}]`, dated the day
     * each ended. Only the type, timing and distance: never the title, route or heart rate.
     * `distanceMeters` only with distance access and when the session recorded any.
     */
    suspend fun workouts(ctx: Context, days: Int, distance: Boolean): JSONArray {
        val zone = ZoneId.systemDefault()
        val today = LocalDate.now(zone)
        val start = today.minusDays((days.coerceAtLeast(1) - 1).toLong()).atStartOfDay(zone).toInstant()
        val sessions = mutableListOf<ExerciseSessionRecord>()
        var page: String? = null
        do {
            val res = client(ctx).readRecords(
                ReadRecordsRequest(ExerciseSessionRecord::class, timeRangeFilter = TimeRangeFilter.after(start), pageToken = page),
            )
            sessions += res.records
            page = res.pageToken
        } while (page != null)
        val out = JSONArray()
        for (s in sessions.filter { !it.endTime.isBefore(start) }.sortedBy { it.endTime }) {
            val o = JSONObject()
                .put("id", s.metadata.id)
                .put("date", s.endTime.atZone(zone).toLocalDate().toString())
                .put("offsetSeconds", zone.rules.getOffset(s.endTime).totalSeconds)
                .put("startMillis", s.startTime.toEpochMilli())
                .put("endMillis", s.endTime.toEpochMilli())
                .put("minutes", Duration.between(s.startTime, s.endTime).toMinutes())
                .put("workout", WORKOUTS[s.exerciseType] ?: "other")
            if (distance) {
                // The records written by the app that recorded the session, added up (Health
                // Connect's own totals skip apps outside its source priority list), so a phone
                // and a watch both counting the run don't double it.
                val meters = runCatching {
                    client(ctx).readRecords(
                        ReadRecordsRequest(
                            DistanceRecord::class,
                            timeRangeFilter = TimeRangeFilter.between(s.startTime, s.endTime),
                            dataOriginFilter = setOf(s.metadata.dataOrigin),
                        ),
                    ).records.sumOf { it.distance.inMeters }
                }.onFailure { android.util.Log.w("rpg", "workout distance: $it") }.getOrDefault(0.0)
                if (meters > 0) o.put("distanceMeters", Math.round(meters))
            }
            out.put(o)
        }
        return out
    }

    /** Debug builds: a 5.2 km run from 07:00 to 07:30 local on [date]. */
    suspend fun insertTestWorkout(ctx: Context, date: String) {
        val zone = ZoneId.systemDefault()
        val day = LocalDate.parse(date)
        val start = day.atTime(7, 0).atZone(zone)
        val end = day.atTime(7, 30).atZone(zone)
        client(ctx).insertRecords(
            listOf<androidx.health.connect.client.records.Record>(
                ExerciseSessionRecord(
                    startTime = start.toInstant(),
                    startZoneOffset = start.offset,
                    endTime = end.toInstant(),
                    endZoneOffset = end.offset,
                    exerciseType = ExerciseSessionRecord.EXERCISE_TYPE_RUNNING,
                    title = "Test run",
                    metadata = Metadata.manualEntry(),
                ),
                DistanceRecord(
                    startTime = start.toInstant(),
                    startZoneOffset = start.offset,
                    endTime = end.toInstant(),
                    endZoneOffset = end.offset,
                    distance = androidx.health.connect.client.units.Length.meters(5_200.0),
                    metadata = Metadata.manualEntry(),
                ),
            ),
        )
    }

    /** Debug builds: a manual steps record from 08:00 to 20:00 local on [date]. */
    suspend fun insertTestSteps(ctx: Context, date: String, steps: Long) {
        val zone = ZoneId.systemDefault()
        val day = LocalDate.parse(date)
        val start = day.atTime(8, 0).atZone(zone)
        val end = day.atTime(20, 0).atZone(zone)
        client(ctx).insertRecords(
            listOf(
                StepsRecord(
                    startTime = start.toInstant(),
                    startZoneOffset = start.offset,
                    endTime = end.toInstant(),
                    endZoneOffset = end.offset,
                    count = steps,
                    metadata = Metadata.manualEntry(),
                ),
            ),
        )
    }
}
