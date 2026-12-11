package dev.rpg.phone

import android.Manifest
import android.app.Activity
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.provider.OpenableColumns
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
import kotlinx.coroutines.withContext
import org.json.JSONObject
import java.io.File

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
class QuestArgs {
    /** rpg-mobile's `ActiveQuest` as JSON; null when no quest is under way. */
    var quest: String? = null
}

@InvokeArg
class DelayArgs {
    var delaySeconds: Int = 0
    var sound: String? = null
    var volume: Float = 0.8f
}

@InvokeArg
class TagArgs {
    var address: String = ""
    var tag: String? = null
}

@InvokeArg
class PlaceArgs {
    var ssid: String = ""
    var tag: String? = null
}

@InvokeArg
class SoundArgs {
    var path: String = ""
    var volume: Float = 0.8f
    var preview: Boolean = false
}

@TauriPlugin(
    permissions = [
        Permission(strings = [Manifest.permission.POST_NOTIFICATIONS], alias = "notifications"),
        Permission(strings = [Manifest.permission.READ_CALL_LOG], alias = "callLog"),
        // Photos: one alias per Android version's permission (see Photos.alias).
        Permission(strings = [Manifest.permission.READ_MEDIA_IMAGES, Manifest.permission.READ_MEDIA_VISUAL_USER_SELECTED], alias = "photos"),
        Permission(strings = [Manifest.permission.READ_MEDIA_IMAGES], alias = "photos13"),
        Permission(strings = [Manifest.permission.READ_EXTERNAL_STORAGE], alias = "storage"),
        Permission(strings = [Manifest.permission.BLUETOOTH_CONNECT], alias = "bluetooth"),
        // Android 12+ only grants precise location when asked for both.
        Permission(strings = [Manifest.permission.ACCESS_FINE_LOCATION, Manifest.permission.ACCESS_COARSE_LOCATION], alias = "location"),
        Permission(strings = [Manifest.permission.ACCESS_BACKGROUND_LOCATION], alias = "backgroundLocation"),
        Permission(strings = [Manifest.permission.ACTIVITY_RECOGNITION], alias = "motion"),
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
            ret.put("exerciseGranted", false)
            invoke.resolve(ret)
            return
        }
        launch(invoke) {
            val granted = Health.granted(activity)
            ret.put("granted", granted.contains(Health.READ))
            ret.put("backgroundGranted", granted.contains(Health.BACKGROUND))
            ret.put("sleepGranted", granted.contains(Health.SLEEP))
            ret.put("exerciseGranted", granted.contains(Health.EXERCISE))
            invoke.resolve(ret)
        }
    }

    /** Health Connect's screen for what's still missing: data types first, then background reads. */
    @Command
    fun requestPermission(invoke: Invoke) {
        if (!Health.available(activity)) {
            invoke.reject("Health Connect is not available on this phone")
            return
        }
        launch(invoke) { askHealth(invoke, Health.granted(activity)) }
    }

    /** The Health Connect screen open now asks for background reads (the last step). */
    private var askingBackground = false
    /** When it was opened: one that closes at once never asked anything. */
    private var askedAt = 0L

    private fun askHealth(invoke: Invoke, granted: Set<String>) {
        val next = Health.nextRequest(activity, granted)
        if (next.isEmpty()) {
            resolveHealth(invoke, granted)
            return
        }
        askingBackground = next == setOf(Health.BACKGROUND)
        askedAt = android.os.SystemClock.elapsedRealtime()
        startActivityForResult(invoke, healthContract.createIntent(activity, next), "healthResult")
    }

    @ActivityCallback
    fun healthResult(invoke: Invoke, result: ActivityResult) {
        launch(invoke) {
            val granted = Health.granted(activity)
            // Closed at once with nothing new: Health Connect wouldn't ask (it sometimes won't
            // for an app that already has some access). Its own page for rpg works instead.
            val instant = android.os.SystemClock.elapsedRealtime() - askedAt < 1_500
            if (instant && Health.nextRequest(activity, granted).isNotEmpty()) {
                startActivityForResult(invoke, Health.settingsIntent(activity), "healthSettingsResult")
                return@launch
            }
            // Data types all granted: go on to background reads. Otherwise (some declined, or
            // that was the background step) stop here.
            val dataGranted = (Health.dataPermissions(activity) - granted).isEmpty()
            if (dataGranted && !askingBackground && Health.nextRequest(activity, granted).isNotEmpty()) {
                askHealth(invoke, granted)
            } else {
                resolveHealth(invoke, granted)
            }
        }
    }

    @ActivityCallback
    fun healthSettingsResult(invoke: Invoke, result: ActivityResult) {
        launch(invoke) { resolveHealth(invoke, Health.granted(activity)) }
    }

    private fun resolveHealth(invoke: Invoke, granted: Set<String>) {
        val ret = JSObject()
        val any = granted.contains(Health.READ) || granted.contains(Health.SLEEP) || granted.contains(Health.EXERCISE)
        ret.put("granted", any)
        invoke.resolve(ret)
        // Background sync starts as soon as there is something to read.
        if (any) runCatching { Background.apply(activity) }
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
        ret.put("photos", Photos.allowed(activity))
        ret.put("photosPartial", Photos.partial(activity))
        ret.put("bluetooth", Devices.allowed(activity))
        ret.put("location", Places.located(activity))
        ret.put("backgroundLocation", Places.background(activity))
        ret.put("locationOn", Places.locationOn(activity))
        ret.put("motion", Motion.allowed(activity))
        invoke.resolve(ret)
    }

    @Command
    fun requestMotion(invoke: Invoke) {
        if (Motion.allowed(activity)) {
            motionResult(invoke)
            return
        }
        requestPermissionForAlias("motion", invoke, "motionResult")
    }

    @PermissionCallback
    fun motionResult(invoke: Invoke) {
        val ret = JSObject()
        ret.put("granted", Motion.allowed(activity))
        invoke.resolve(ret)
        if (Motion.allowed(activity)) runCatching { Background.apply(activity) }
    }

    /**
     * Android asks in two steps: precise location ("While using the app"), then "Allow all the
     * time" on its settings page. One tap goes through both.
     */
    @Command
    fun requestLocation(invoke: Invoke) {
        when {
            Places.allowed(activity) -> locationResult(invoke)
            Places.located(activity) -> requestPermissionForAlias("backgroundLocation", invoke, "locationResult")
            else -> requestPermissionForAlias("location", invoke, "foregroundLocationResult")
        }
    }

    /** The first step's answer: straight on to the second when it was a yes. */
    @PermissionCallback
    fun foregroundLocationResult(invoke: Invoke) {
        if (Places.located(activity) && !Places.background(activity)) {
            requestPermissionForAlias("backgroundLocation", invoke, "locationResult")
        } else {
            locationResult(invoke)
        }
    }

    @PermissionCallback
    fun locationResult(invoke: Invoke) {
        val ret = JSObject()
        ret.put("granted", Places.located(activity))
        ret.put("background", Places.background(activity))
        invoke.resolve(ret)
        runCatching { Background.apply(activity) }
    }

    @Command
    fun places(invoke: Invoke) {
        invoke.resolve(JSObject(Places.list(activity).toString()))
    }

    @Command
    fun setPlaceTag(invoke: Invoke) {
        val args = invoke.parseArgs(PlaceArgs::class.java)
        Places.setTag(activity, args.ssid, args.tag)
        invoke.resolve(JSObject())
        runCatching { Background.apply(activity) }
    }

    @Command
    fun requestBluetooth(invoke: Invoke) {
        if (Devices.allowed(activity)) {
            bluetoothResult(invoke)
            return
        }
        requestPermissionForAlias("bluetooth", invoke, "bluetoothResult")
    }

    @PermissionCallback
    fun bluetoothResult(invoke: Invoke) {
        val ret = JSObject()
        ret.put("granted", Devices.allowed(activity))
        invoke.resolve(ret)
    }

    @Command
    fun pairedDevices(invoke: Invoke) {
        invoke.resolve(JSObject(JSONObject().put("devices", Devices.paired(activity)).toString()))
    }

    @Command
    fun setDeviceTag(invoke: Invoke) {
        val args = invoke.parseArgs(TagArgs::class.java)
        Devices.setTag(activity, args.address, args.tag)
        invoke.resolve(JSObject())
        runCatching { Background.apply(activity) }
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
    fun requestPhotos(invoke: Invoke) {
        if (Photos.allowed(activity)) {
            photosResult(invoke)
            return
        }
        requestPermissionForAlias(Photos.alias, invoke, "photosResult")
    }

    @PermissionCallback
    fun photosResult(invoke: Invoke) {
        val ret = JSObject()
        ret.put("granted", Photos.allowed(activity))
        invoke.resolve(ret)
        if (Photos.allowed(activity)) runCatching { Background.apply(activity) }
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

    @Command
    fun insertTestWorkout(invoke: Invoke) {
        if (!Health.debuggable(activity)) {
            invoke.reject("test workouts are only available in debug builds")
            return
        }
        val args = invoke.parseArgs(InsertArgs::class.java)
        launch(invoke) {
            Health.insertTestWorkout(activity, args.date)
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
        val args = invoke.parseArgs(DelayArgs::class.java)
        val delay = args.delaySeconds.coerceIn(0, 60)
        val ctx = activity.applicationContext
        Prefs.enqueue(
            ctx,
            listOf(
                Banner(
                    "gold",
                    "Test Banner",
                    "This is what an unlock looks like. Somewhere, a step counter is very proud of you.",
                    1000,
                    args.sound ?: "",
                    args.volume,
                ),
            ),
        )
        Handler(Looper.getMainLooper()).postDelayed({ Presenter.flush(ctx) }, delay * 1000L)
        invoke.resolve(JSObject())
    }

    /** The quest under way changed (or is gone): update its ongoing notification. */
    @Command
    fun showQuest(invoke: Invoke) {
        val args = invoke.parseArgs(QuestArgs::class.java)
        Notifications.showQuest(activity, args.quest?.let { runCatching { JSONObject(it) }.getOrNull() })
        invoke.resolve(JSObject())
    }

    /** The offer was answered in the app: drop its notification. */
    @Command
    fun cancelOffer(invoke: Invoke) {
        Notifications.cancelOffer(activity)
        invoke.resolve(JSObject())
    }

    // ---- Sounds ----

    /** A banner's buzz and sound (an empty path just buzzes), as the ringer and Do Not Disturb
     *  allow; or a preview, which always plays. */
    @Command
    fun playSound(invoke: Invoke) {
        val args = invoke.parseArgs(SoundArgs::class.java)
        val ret = JSObject()
        if (args.preview) {
            ret.put("played", Sounds.play(activity, args.path, args.volume, preview = true))
        } else {
            Sounds.alert(activity, args.path, args.volume)
            ret.put("played", true)
        }
        invoke.resolve(ret)
    }

    /** Lets the player pick an audio file and copies it into the cache: `{path}`, or `{}` when cancelled. */
    @Command
    fun pickSound(invoke: Invoke) {
        val intent = Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
            addCategory(Intent.CATEGORY_OPENABLE)
            type = "audio/*"
        }
        startActivityForResult(invoke, intent, "soundPicked")
    }

    @ActivityCallback
    fun soundPicked(invoke: Invoke, result: ActivityResult) {
        val uri = result.data?.data
        if (result.resultCode != Activity.RESULT_OK || uri == null) {
            invoke.resolve(JSObject())
            return
        }
        launch(invoke) {
            val path = withContext(Dispatchers.IO) { copyPicked(uri) }
            val ret = JSObject()
            ret.put("path", path)
            invoke.resolve(ret)
        }
    }

    /** Copies a picked document into `cache/picked/<its name>`. */
    private fun copyPicked(uri: Uri): String {
        var name = "sound"
        activity.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { c ->
            if (c.moveToFirst() && !c.isNull(0)) name = c.getString(0)
        }
        // Just the file name: no folders, nothing hidden.
        name = name.substringAfterLast('/').trimStart('.').ifEmpty { "sound" }
        val dir = File(activity.cacheDir, "picked").apply { mkdirs() }
        val out = File(dir, name)
        activity.contentResolver.openInputStream(uri)?.use { input -> out.outputStream().use { input.copyTo(it) } }
            ?: throw IllegalStateException("could not read the picked file")
        return out.absolutePath
    }
}
