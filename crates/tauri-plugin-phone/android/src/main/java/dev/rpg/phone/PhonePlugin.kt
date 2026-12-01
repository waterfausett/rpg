package dev.rpg.phone

import android.Manifest
import android.app.Activity
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import androidx.activity.result.ActivityResult
import androidx.health.connect.client.PermissionController
import app.tauri.annotation.ActivityCallback
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.Permission
import app.tauri.annotation.PermissionCallback
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.launch
import org.json.JSONObject

@InvokeArg
class DaysArgs {
    var days: Int = 30
}

@InvokeArg
class InsertArgs {
    var date: String = ""
    var steps: Long = 0
}

@InvokeArg
class ModeArgs {
    var mode: String = Prefs.SCHEDULED
}

@InvokeArg
class HomeArgs {
    var home: String = ""
}

@InvokeArg
class DelayArgs {
    var delaySeconds: Int = 0
}

@TauriPlugin(
    permissions = [
        Permission(strings = [Manifest.permission.POST_NOTIFICATIONS], alias = "notifications"),
        Permission(strings = [Manifest.permission.READ_CALL_LOG], alias = "callLog"),
    ],
)
class PhonePlugin(private val activity: Activity) : Plugin(activity) {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main)
    private val healthContract = PermissionController.createRequestPermissionResultContract()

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

    // ---- Health Connect ----

    @Command
    fun status(invoke: Invoke) {
        val ret = JSObject()
        val available = Health.available(activity)
        ret.put("available", available)
        ret.put(
            "sdkStatus",
            when (androidx.health.connect.client.HealthConnectClient.getSdkStatus(activity)) {
                androidx.health.connect.client.HealthConnectClient.SDK_AVAILABLE -> "available"
                androidx.health.connect.client.HealthConnectClient.SDK_UNAVAILABLE_PROVIDER_UPDATE_REQUIRED -> "update_required"
                else -> "unavailable"
            },
        )
        if (!available) {
            ret.put("granted", false)
            ret.put("backgroundGranted", false)
            ret.put("sleepGranted", false)
            invoke.resolve(ret)
            return
        }
        launch(invoke) {
            val granted = Health.granted(activity)
            ret.put("granted", granted.contains(Health.READ))
            ret.put("backgroundGranted", granted.contains(Health.BACKGROUND))
            ret.put("sleepGranted", granted.contains(Health.SLEEP))
            invoke.resolve(ret)
        }
    }

    @Command
    fun requestPermission(invoke: Invoke) {
        if (!Health.available(activity)) {
            invoke.reject("Health Connect is not available on this phone")
            return
        }
        startActivityForResult(invoke, healthContract.createIntent(activity, Health.wanted(activity)), "healthResult")
    }

    @ActivityCallback
    fun healthResult(invoke: Invoke, result: ActivityResult) {
        val granted = healthContract.parseResult(result.resultCode, result.data)
        val ret = JSObject()
        ret.put("granted", granted.contains(Health.READ) || granted.contains(Health.SLEEP))
        invoke.resolve(ret)
        // Background sync starts as soon as there is something to read.
        if (granted.contains(Health.READ) || granted.contains(Health.SLEEP)) runCatching { Background.apply(activity) }
    }

    @Command
    fun dailyData(invoke: Invoke) {
        val args = invoke.parseArgs(DaysArgs::class.java)
        launch(invoke) { invoke.resolve(JSObject(Sync.collect(activity, args.days).toString())) }
    }

    // ---- Usage access and the call log ----

    @Command
    fun accessStatus(invoke: Invoke) {
        val ret = JSObject()
        ret.put("usage", Usage.allowed(activity))
        ret.put("callLog", Calls.allowed(activity))
        invoke.resolve(ret)
    }

    @Command
    fun recentApps(invoke: Invoke) {
        if (!Usage.allowed(activity)) {
            invoke.reject("usage access is off")
            return
        }
        launch(invoke) {
            val apps = kotlinx.coroutines.withContext(Dispatchers.IO) { Usage.recentApps(activity) }
            invoke.resolve(JSObject(JSONObject().put("apps", apps).toString()))
        }
    }

    @Command
    fun requestUsage(invoke: Invoke) {
        startActivityForResult(invoke, Usage.settingsIntent(activity), "usageResult")
    }

    @ActivityCallback
    fun usageResult(invoke: Invoke, result: ActivityResult) {
        val ret = JSObject()
        ret.put("granted", Usage.allowed(activity))
        invoke.resolve(ret)
        if (Usage.allowed(activity)) runCatching { Background.apply(activity) }
    }

    @Command
    fun requestCallLog(invoke: Invoke) {
        if (Calls.allowed(activity)) {
            callLogResult(invoke)
            return
        }
        requestPermissionForAlias("callLog", invoke, "callLogResult")
    }

    @PermissionCallback
    fun callLogResult(invoke: Invoke) {
        val ret = JSObject()
        ret.put("granted", Calls.allowed(activity))
        invoke.resolve(ret)
        if (Calls.allowed(activity)) runCatching { Background.apply(activity) }
    }

    @Command
    fun insertTestSteps(invoke: Invoke) {
        if (!Health.debuggable(activity)) {
            invoke.reject("test steps are only available in debug builds")
            return
        }
        val args = invoke.parseArgs(InsertArgs::class.java)
        launch(invoke) {
            Health.insertTestSteps(activity, args.date, args.steps)
            invoke.resolve(JSObject())
        }
    }

    // ---- Banners and background ----

    private fun bannerStatusObject(): JSObject {
        val ret = JSObject()
        ret.put("overlay", Presenter.overlayAllowed(activity))
        ret.put("notifications", Notifications.allowed(activity))
        ret.put("mode", Prefs.mode(activity))
        return ret
    }

    @Command
    fun bannerStatus(invoke: Invoke) {
        invoke.resolve(bannerStatusObject())
    }

    @Command
    fun requestOverlay(invoke: Invoke) {
        val intent = Intent(Settings.ACTION_MANAGE_OVERLAY_PERMISSION, Uri.parse("package:${activity.packageName}"))
        startActivityForResult(invoke, intent, "overlayResult")
    }

    @ActivityCallback
    fun overlayResult(invoke: Invoke, result: ActivityResult) {
        val ret = JSObject()
        ret.put("granted", Presenter.overlayAllowed(activity))
        invoke.resolve(ret)
    }

    @Command
    fun requestNotifications(invoke: Invoke) {
        if (Build.VERSION.SDK_INT < 33 || Notifications.allowed(activity)) {
            val ret = JSObject()
            ret.put("granted", Notifications.allowed(activity))
            invoke.resolve(ret)
            return
        }
        requestPermissionForAlias("notifications", invoke, "notificationsResult")
    }

    @PermissionCallback
    fun notificationsResult(invoke: Invoke) {
        val ret = JSObject()
        ret.put("granted", Notifications.allowed(activity))
        invoke.resolve(ret)
    }

    @Command
    fun setBackgroundMode(invoke: Invoke) {
        val mode = invoke.parseArgs(ModeArgs::class.java).mode
        if (mode != Prefs.SCHEDULED && mode != Prefs.SERVICE) {
            invoke.reject("unknown mode `$mode`")
            return
        }
        Prefs.setMode(activity, mode)
        try {
            Background.apply(activity)
            invoke.resolve(JSObject())
        } catch (e: Exception) {
            invoke.reject(e.message ?: e.toString())
        }
    }

    @Command
    fun startBackground(invoke: Invoke) {
        val home = invoke.parseArgs(HomeArgs::class.java).home
        if (home.isNotEmpty()) Prefs.setHome(activity, home)
        try {
            Background.apply(activity)
            invoke.resolve(JSObject())
        } catch (e: Exception) {
            invoke.reject(e.message ?: e.toString())
        }
    }

    @Command
    fun testBanner(invoke: Invoke) {
        val delay = invoke.parseArgs(DelayArgs::class.java).delaySeconds.coerceIn(0, 60)
        val ctx = activity.applicationContext
        Prefs.enqueue(
            ctx,
            listOf(
                Banner(
                    "gold",
                    "Test Banner",
                    "This is what an unlock looks like. Somewhere, a step counter is very proud of you.",
                    1000,
                ),
            ),
        )
        Handler(Looper.getMainLooper()).postDelayed({ Presenter.flush(ctx) }, delay * 1000L)
        invoke.resolve(JSObject())
    }
}
