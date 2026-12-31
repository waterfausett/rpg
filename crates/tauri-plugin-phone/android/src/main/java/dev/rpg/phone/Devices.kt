package dev.rpg.phone

import android.Manifest
import android.annotation.SuppressLint
import android.bluetooth.BluetoothDevice
import android.bluetooth.BluetoothManager
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import androidx.core.content.ContextCompat
import java.time.Instant
import java.time.LocalDate
import java.time.ZoneId
import org.json.JSONArray
import org.json.JSONObject

/**
 * Bluetooth devices the player tagged (car, headphones, ...): how long each was connected.
 * Only tagged devices are tracked, and a session keeps only the tag and its timing, never the
 * device's name or address. Tags live here, by device address, since the receiver needs them
 * while rpg isn't running.
 */
object Devices {
    val TAGS = listOf("car", "headphones", "speaker", "watch", "other")

    /** How long finished sessions are kept for syncs to read. */
    private const val KEEP_DAYS = 35L

    private fun prefs(ctx: Context) = ctx.getSharedPreferences("rpg_devices", Context.MODE_PRIVATE)

    /** Android 12+ asks for "Nearby devices"; before that, paired devices are readable without asking. */
    fun allowed(ctx: Context): Boolean =
        Build.VERSION.SDK_INT < 31 ||
            ContextCompat.checkSelfPermission(ctx, Manifest.permission.BLUETOOTH_CONNECT) == PackageManager.PERMISSION_GRANTED

    private fun tags(ctx: Context) = JSONObject(prefs(ctx).getString("tags", "{}") ?: "{}")

    /** Some device is tagged, so there may be sessions to read. */
    fun tracking(ctx: Context): Boolean = tags(ctx).length() > 0

    @Synchronized
    fun setTag(ctx: Context, address: String, tag: String?) {
        val t = tags(ctx)
        if (tag.isNullOrEmpty()) t.remove(address) else t.put(address, tag)
        // A device no longer tagged stops being tracked mid-session too.
        val open = JSONObject(prefs(ctx).getString("open", "{}") ?: "{}")
        if (!t.has(address)) open.remove(address)
        prefs(ctx).edit().putString("tags", t.toString()).putString("open", open.toString()).apply()
    }

    /** Paired devices, by name, with their tags: `[{address, name, tag?}]`. Empty without access. */
    @SuppressLint("MissingPermission")
    fun paired(ctx: Context): JSONArray {
        val out = JSONArray()
        if (!allowed(ctx)) return out
        val adapter = ctx.getSystemService(BluetoothManager::class.java)?.adapter ?: return out
        val t = tags(ctx)
        val devices = runCatching { adapter.bondedDevices }.getOrNull().orEmpty()
        for (d in devices.sortedBy { (it.name ?: it.address).lowercase() }) {
            val o = JSONObject().put("address", d.address).put("name", d.name ?: d.address)
            t.optString(d.address).takeIf { it.isNotEmpty() }?.let { o.put("tag", it) }
            out.put(o)
        }
        return out
    }

    @Synchronized
    fun connected(ctx: Context, address: String, at: Long) {
        if (!tags(ctx).has(address)) return
        val open = JSONObject(prefs(ctx).getString("open", "{}") ?: "{}")
        // A connect without a disconnect before it (the phone died): the old session is lost.
        open.put(address, at)
        prefs(ctx).edit().putString("open", open.toString()).apply()
    }

    @Synchronized
    fun disconnected(ctx: Context, address: String, at: Long) {
        val open = JSONObject(prefs(ctx).getString("open", "{}") ?: "{}")
        if (!open.has(address)) return
        val start = open.getLong(address)
        open.remove(address)
        val tag = tags(ctx).optString(address)
        val log = JSONArray(prefs(ctx).getString("log", "[]") ?: "[]")
        val cutoff = at - KEEP_DAYS * 86_400_000L
        val kept = JSONArray()
        for (i in 0 until log.length()) log.getJSONObject(i).takeIf { it.getLong("end") >= cutoff }?.let { kept.put(it) }
        if (tag.isNotEmpty() && at > start) kept.put(JSONObject().put("tag", tag).put("start", start).put("end", at))
        prefs(ctx).edit().putString("open", open.toString()).putString("log", kept.toString()).apply()
    }

    /**
     * Sessions that ended in the last [days] local days, oldest first: `[{id, date,
     * offsetSeconds, startMillis, endMillis, minutes, device}]`, dated the day each ended.
     */
    fun sessions(ctx: Context, days: Int): JSONArray {
        val zone = ZoneId.systemDefault()
        val first = LocalDate.now(zone).minusDays((days.coerceAtLeast(1) - 1).toLong())
        val start = first.atStartOfDay(zone).toInstant().toEpochMilli()
        val log = JSONArray(prefs(ctx).getString("log", "[]") ?: "[]")
        val out = JSONArray()
        val items = (0 until log.length()).map { log.getJSONObject(it) }.filter { it.getLong("end") >= start }.sortedBy { it.getLong("end") }
        for (s in items) {
            val end = Instant.ofEpochMilli(s.getLong("end"))
            val tag = s.getString("tag")
            out.put(
                JSONObject()
                    .put("id", "$tag-${s.getLong("start")}")
                    .put("date", end.atZone(zone).toLocalDate().toString())
                    .put("offsetSeconds", zone.rules.getOffset(end).totalSeconds)
                    .put("startMillis", s.getLong("start"))
                    .put("endMillis", s.getLong("end"))
                    .put("minutes", (s.getLong("end") - s.getLong("start")) / 60_000)
                    .put("device", tag),
            )
        }
        return out
    }
}

/** Bluetooth connections and disconnections, delivered even while rpg isn't running. */
class DeviceReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val device: BluetoothDevice? =
            if (Build.VERSION.SDK_INT >= 33) intent.getParcelableExtra(BluetoothDevice.EXTRA_DEVICE, BluetoothDevice::class.java)
            else @Suppress("DEPRECATION") intent.getParcelableExtra(BluetoothDevice.EXTRA_DEVICE)
        val address = device?.address ?: return
        val now = System.currentTimeMillis()
        when (intent.action) {
            BluetoothDevice.ACTION_ACL_CONNECTED -> Devices.connected(context, address, now)
            BluetoothDevice.ACTION_ACL_DISCONNECTED -> Devices.disconnected(context, address, now)
        }
    }
}
