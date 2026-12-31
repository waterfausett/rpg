package dev.rpg.phone

import android.Manifest
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.location.LocationManager
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.net.wifi.WifiManager
import android.os.Build
import android.util.Log
import androidx.core.content.ContextCompat
import java.time.Instant
import java.time.LocalDate
import java.time.ZoneId
import org.json.JSONArray
import org.json.JSONObject

/**
 * Places, by Wi-Fi: the player tags networks (home, work, gym, ...) and rpg times each stay on
 * one. Only the current network's name is read, never the phone's location, and only tagged
 * names are kept. A visit keeps just its tag and timing.
 *
 * Android only shows the network's name with location access ("Allow all the time" while rpg
 * is closed). Arrivals are heard as they happen (a network callback that wakes rpg, re-armed
 * each time a check finds no Wi-Fi); leaving is noticed at the next check (each background
 * sync, or right away in "Always on" mode).
 */
object Places {
    val TAGS = listOf("home", "work", "gym", "school", "other")

    /** How long finished visits are kept for syncs to read. */
    private const val KEEP_DAYS = 35L
    /** Back on the same place within this long: one visit (a router restart, a dead spot). */
    private const val REJOIN_MS = 10 * 60_000L

    private fun prefs(ctx: Context) = ctx.getSharedPreferences("rpg_places", Context.MODE_PRIVATE)

    private fun granted(ctx: Context, p: String) = ContextCompat.checkSelfPermission(ctx, p) == PackageManager.PERMISSION_GRANTED

    /** Precise location: what Android needs to show the Wi-Fi network's name. */
    fun located(ctx: Context): Boolean = granted(ctx, Manifest.permission.ACCESS_FINE_LOCATION)

    /** "Allow all the time": the name is readable while rpg is closed too. */
    fun background(ctx: Context): Boolean =
        Build.VERSION.SDK_INT < 29 || granted(ctx, Manifest.permission.ACCESS_BACKGROUND_LOCATION)

    fun allowed(ctx: Context): Boolean = located(ctx) && background(ctx)

    /** The phone's location switch (Wi-Fi names are hidden while it's off). */
    fun locationOn(ctx: Context): Boolean {
        val lm = ctx.getSystemService(LocationManager::class.java) ?: return false
        return if (Build.VERSION.SDK_INT >= 28) lm.isLocationEnabled else true
    }

    private fun tags(ctx: Context) = JSONObject(prefs(ctx).getString("tags", "{}") ?: "{}")

    /** Some network is tagged, so there may be visits to read. */
    fun tracking(ctx: Context): Boolean = tags(ctx).length() > 0

    /** The connected Wi-Fi network's name, or null (none, or Android won't say). */
    @Suppress("DEPRECATION")
    fun current(ctx: Context): String? {
        if (!located(ctx)) return null
        val wifi = ctx.applicationContext.getSystemService(WifiManager::class.java) ?: return null
        val info = runCatching { wifi.connectionInfo }.getOrNull() ?: return null
        if (info.networkId == -1) return null
        val ssid = info.ssid?.removeSurrounding("\"") ?: return null
        return ssid.takeIf { it.isNotEmpty() && it != WifiManager.UNKNOWN_SSID && it != "<unknown ssid>" }
    }

    /** `{current?, places: [{ssid, tag}]}`: tagged networks by name, and the connected one. */
    fun list(ctx: Context): JSONObject {
        val t = tags(ctx)
        val places = JSONArray()
        for (ssid in t.keys().asSequence().sortedBy { it.lowercase() }) {
            places.put(JSONObject().put("ssid", ssid).put("tag", t.getString(ssid)))
        }
        val out = JSONObject().put("places", places)
        current(ctx)?.let { out.put("current", it) }
        return out
    }

    @Synchronized
    fun setTag(ctx: Context, ssid: String, tag: String?) {
        val t = tags(ctx)
        if (tag.isNullOrEmpty()) t.remove(ssid) else t.put(ssid, tag)
        val edit = prefs(ctx).edit().putString("tags", t.toString())
        // A visit under way follows its network's new tag, or stops with it.
        openVisit(ctx)?.takeIf { it.getString("ssid") == ssid }?.let { open ->
            if (t.has(ssid)) edit.putString("open", open.put("tag", t.getString(ssid)).toString()) else edit.remove("open")
        }
        edit.apply()
        check(ctx)
        watch(ctx)
    }

    private fun openVisit(ctx: Context) = prefs(ctx).getString("open", null)?.let { JSONObject(it) }

    /**
     * Compares the connected network with the visit under way: ends it when the phone is on
     * another network (or none), starts one on a tagged network. [leftNow]: the network was
     * just lost, so the visit ends now; otherwise it ends when it was last seen.
     */
    @Synchronized
    fun check(ctx: Context, leftNow: Boolean = false) {
        if (!tracking(ctx)) return
        val now = System.currentTimeMillis()
        val ssid = current(ctx)
        // Without the name (no access, or location switched off) nothing can be told apart.
        if (ssid == null && (!located(ctx) || !locationOn(ctx))) return
        val tag = ssid?.let { tags(ctx).optString(it) }?.takeIf { it.isNotEmpty() }
        val prefs = prefs(ctx)
        var open = openVisit(ctx)
        val log = JSONArray(prefs.getString("log", "[]") ?: "[]")
        if (open != null && open.getString("ssid") != ssid) {
            val end = if (leftNow) now else open.getLong("seen")
            val start = open.getLong("start")
            if (end - start >= 60_000) log.put(JSONObject().put("tag", open.getString("tag")).put("start", start).put("end", end))
            Log.i("rpg", "left a ${open.getString("tag")} visit after ${(end - start) / 60_000} min")
            open = null
        }
        if (tag != null && open == null) {
            var start = now
            // Back soon enough: the visit before carries on.
            val last = if (log.length() > 0) log.getJSONObject(log.length() - 1) else null
            if (last != null && last.getString("tag") == tag && now - last.getLong("end") <= REJOIN_MS) {
                start = last.getLong("start")
                log.remove(log.length() - 1)
            }
            open = JSONObject().put("ssid", ssid).put("tag", tag).put("start", start)
            Log.i("rpg", "arrived at a $tag visit")
        }
        open?.put("seen", now)
        val cutoff = now - KEEP_DAYS * 86_400_000L
        val kept = JSONArray()
        for (i in 0 until log.length()) log.getJSONObject(i).takeIf { it.getLong("end") >= cutoff }?.let { kept.put(it) }
        val edit = prefs.edit().putString("log", kept.toString())
        if (open != null) edit.putString("open", open.toString()) else edit.remove("open")
        edit.apply()
        // Off Wi-Fi: listen for the next network (Android drops the listener after each one).
        if (ssid == null) watch(ctx)
    }

    /**
     * Visits that ended in the last [days] local days, oldest first: `[{id, date, offsetSeconds,
     * startMillis, endMillis, minutes, place}]`, dated the day each began.
     */
    fun visits(ctx: Context, days: Int): JSONArray {
        val zone = ZoneId.systemDefault()
        val first = LocalDate.now(zone).minusDays((days.coerceAtLeast(1) - 1).toLong())
        val from = first.atStartOfDay(zone).toInstant().toEpochMilli()
        val log = JSONArray(prefs(ctx).getString("log", "[]") ?: "[]")
        val out = JSONArray()
        val items = (0 until log.length()).map { log.getJSONObject(it) }.filter { it.getLong("end") >= from }.sortedBy { it.getLong("start") }
        for (v in items) {
            val start = Instant.ofEpochMilli(v.getLong("start"))
            val tag = v.getString("tag")
            out.put(
                JSONObject()
                    .put("id", "$tag-${v.getLong("start")}")
                    .put("date", start.atZone(zone).toLocalDate().toString())
                    .put("offsetSeconds", zone.rules.getOffset(start).totalSeconds)
                    .put("startMillis", v.getLong("start"))
                    .put("endMillis", v.getLong("end"))
                    .put("minutes", (v.getLong("end") - v.getLong("start")) / 60_000)
                    .put("place", tag),
            )
        }
        return out
    }

    private fun pending(ctx: Context): PendingIntent {
        // Mutable: Android adds the network to it. Explicit, so that's allowed.
        val flags = PendingIntent.FLAG_UPDATE_CURRENT or (if (Build.VERSION.SDK_INT >= 31) PendingIntent.FLAG_MUTABLE else 0)
        return PendingIntent.getBroadcast(ctx, 0, Intent(ctx, PlaceReceiver::class.java), flags)
    }

    /**
     * Asks Android to wake rpg when a Wi-Fi network connects, or stops asking when nothing is
     * tagged. Android answers once (right away if Wi-Fi is already up) and then drops the
     * request, so it's renewed whenever rpg starts and whenever a check finds no Wi-Fi; renewing
     * from the answer itself would loop while connected. The same intent replaces an earlier
     * request.
     */
    fun watch(ctx: Context) {
        val cm = ctx.getSystemService(ConnectivityManager::class.java) ?: return
        val pi = pending(ctx)
        runCatching {
            if (tracking(ctx) && located(ctx)) {
                val request = NetworkRequest.Builder().addTransportType(NetworkCapabilities.TRANSPORT_WIFI).build()
                cm.registerNetworkCallback(request, pi)
            } else {
                cm.unregisterNetworkCallback(pi)
            }
        }.onFailure { Log.w("rpg", "Wi-Fi watch: ${it.message}") }
    }
}

/** A Wi-Fi network connected (see [Places.watch]), also while rpg isn't running. */
class PlaceReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        runCatching { Places.check(context.applicationContext) }
    }
}
