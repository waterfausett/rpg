package dev.rpg.health

import android.app.Activity
import android.content.pm.ApplicationInfo
import androidx.activity.result.ActivityResult
import androidx.health.connect.client.HealthConnectClient
import androidx.health.connect.client.PermissionController
import androidx.health.connect.client.permission.HealthPermission
import androidx.health.connect.client.records.StepsRecord
import androidx.health.connect.client.records.metadata.Metadata
import androidx.health.connect.client.request.AggregateGroupByPeriodRequest
import androidx.health.connect.client.time.TimeRangeFilter
import app.tauri.annotation.ActivityCallback
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSArray
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import java.time.LocalDate
import java.time.Period
import java.time.ZoneId
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.launch

@InvokeArg
class DaysArgs {
    var days: Int = 30
}

@InvokeArg
class InsertArgs {
    var date: String = ""
    var steps: Long = 0
}

@TauriPlugin
class HealthPlugin(private val activity: Activity) : Plugin(activity) {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main)
    private val contract = PermissionController.createRequestPermissionResultContract()
    private val read = HealthPermission.getReadPermission(StepsRecord::class)
    private val write = HealthPermission.getWritePermission(StepsRecord::class)

    private val debuggable: Boolean
        get() = (activity.applicationInfo.flags and ApplicationInfo.FLAG_DEBUGGABLE) != 0

    /** Read access, plus write access in debug builds for test data. */
    private val wanted: Set<String>
        get() = if (debuggable) setOf(read, write) else setOf(read)

    private fun sdkStatus(): Int = HealthConnectClient.getSdkStatus(activity)

    private fun client(): HealthConnectClient = HealthConnectClient.getOrCreate(activity)

    /** Runs [block] on the main scope and rejects [invoke] with anything it throws. */
    private fun launch(invoke: Invoke, block: suspend () -> Unit) {
        scope.launch {
            try {
                block()
            } catch (e: Exception) {
                invoke.reject(e.message ?: e.toString())
            }
        }
    }

    @Command
    fun status(invoke: Invoke) {
        val sdk = sdkStatus()
        val ret = JSObject()
        ret.put("available", sdk == HealthConnectClient.SDK_AVAILABLE)
        ret.put(
            "sdkStatus",
            when (sdk) {
                HealthConnectClient.SDK_AVAILABLE -> "available"
                HealthConnectClient.SDK_UNAVAILABLE_PROVIDER_UPDATE_REQUIRED -> "update_required"
                else -> "unavailable"
            },
        )
        if (sdk != HealthConnectClient.SDK_AVAILABLE) {
            ret.put("granted", false)
            invoke.resolve(ret)
            return
        }
        launch(invoke) {
            ret.put("granted", client().permissionController.getGrantedPermissions().contains(read))
            invoke.resolve(ret)
        }
    }

    @Command
    fun requestPermission(invoke: Invoke) {
        if (sdkStatus() != HealthConnectClient.SDK_AVAILABLE) {
            invoke.reject("Health Connect is not available on this phone")
            return
        }
        startActivityForResult(invoke, contract.createIntent(activity, wanted), "permissionResult")
    }

    @ActivityCallback
    fun permissionResult(invoke: Invoke, result: ActivityResult) {
        val granted = contract.parseResult(result.resultCode, result.data)
        val ret = JSObject()
        ret.put("granted", granted.contains(read))
        invoke.resolve(ret)
    }

    @Command
    fun dailySteps(invoke: Invoke) {
        val args = invoke.parseArgs(DaysArgs::class.java)
        launch(invoke) {
            val zone = ZoneId.systemDefault()
            val today = LocalDate.now(zone)
            val start = today.minusDays((args.days.coerceAtLeast(1) - 1).toLong()).atStartOfDay()
            val end = today.plusDays(1).atStartOfDay()
            val buckets = client().aggregateGroupByPeriod(
                AggregateGroupByPeriodRequest(
                    metrics = setOf(StepsRecord.COUNT_TOTAL),
                    timeRangeFilter = TimeRangeFilter.between(start, end),
                    timeRangeSlicer = Period.ofDays(1),
                ),
            )
            val days = JSArray()
            for (b in buckets) {
                val steps = b.result[StepsRecord.COUNT_TOTAL] ?: continue
                if (steps <= 0) continue
                val day = JSObject()
                day.put("date", b.startTime.toLocalDate().toString())
                day.put("steps", steps)
                day.put("offsetSeconds", zone.rules.getOffset(b.startTime.atZone(zone).toInstant()).totalSeconds)
                days.put(day)
            }
            val ret = JSObject()
            ret.put("today", today.toString())
            ret.put("days", days)
            invoke.resolve(ret)
        }
    }

    @Command
    fun insertTestSteps(invoke: Invoke) {
        if (!debuggable) {
            invoke.reject("test steps are only available in debug builds")
            return
        }
        val args = invoke.parseArgs(InsertArgs::class.java)
        launch(invoke) {
            val zone = ZoneId.systemDefault()
            val day = LocalDate.parse(args.date)
            // 08:00 to 20:00 local, so the record sits inside that day.
            val start = day.atTime(8, 0).atZone(zone)
            val end = day.atTime(20, 0).atZone(zone)
            client().insertRecords(
                listOf(
                    StepsRecord(
                        startTime = start.toInstant(),
                        startZoneOffset = start.offset,
                        endTime = end.toInstant(),
                        endZoneOffset = end.offset,
                        count = args.steps,
                        metadata = Metadata.manualEntry(),
                    ),
                ),
            )
            invoke.resolve(JSObject())
        }
    }
}
