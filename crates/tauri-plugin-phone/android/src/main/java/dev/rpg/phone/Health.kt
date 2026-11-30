package dev.rpg.phone

import android.content.Context
import android.content.pm.ApplicationInfo
import androidx.health.connect.client.HealthConnectClient
import androidx.health.connect.client.HealthConnectFeatures
import androidx.health.connect.client.permission.HealthPermission
import androidx.health.connect.client.records.StepsRecord
import androidx.health.connect.client.records.metadata.Metadata
import androidx.health.connect.client.request.AggregateGroupByPeriodRequest
import androidx.health.connect.client.time.TimeRangeFilter
import java.time.LocalDate
import java.time.Period
import java.time.ZoneId
import org.json.JSONArray
import org.json.JSONObject

/** Health Connect access, shared by the plugin (app on screen) and background sync. */
object Health {
    val READ = HealthPermission.getReadPermission(StepsRecord::class)
    val WRITE = HealthPermission.getWritePermission(StepsRecord::class)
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

    /** Read access, background reads where supported, and write access in debug builds (test data). */
    fun wanted(ctx: Context): Set<String> {
        val perms = mutableSetOf(READ)
        if (backgroundSupported(ctx)) perms += BACKGROUND
        if (debuggable(ctx)) perms += WRITE
        return perms
    }

    suspend fun granted(ctx: Context): Set<String> = client(ctx).permissionController.getGrantedPermissions()

    /**
     * Step totals for the last [days] local days, today included, as the JSON rpg-core's
     * `DailySteps` expects: `{today, days: [{date, steps, offsetSeconds}]}`. Days without
     * steps are left out.
     */
    suspend fun dailySteps(ctx: Context, days: Int): JSONObject {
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
        return JSONObject().put("today", today.toString()).put("days", out)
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
