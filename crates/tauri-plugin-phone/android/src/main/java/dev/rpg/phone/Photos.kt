package dev.rpg.phone

import android.Manifest
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.provider.MediaStore
import android.util.Log
import androidx.core.content.ContextCompat
import java.time.Instant
import java.time.LocalDate
import java.time.ZoneId
import org.json.JSONArray
import org.json.JSONObject

/**
 * Photos taken with the camera, from the photo library's index (MediaStore): only when each was
 * taken, never the image, its name or where it was taken. "Camera" means saved by a camera app
 * (one that opens for the camera intents) or under `DCIM/` (where most cameras save, and the only
 * test before Android 10, which doesn't record the saving app). That leaves out downloads and
 * pictures saved from chat apps; screenshot folders are left out by name.
 */
object Photos {
    /** The permission that reads every photo on this Android version. */
    private val READ: String =
        if (Build.VERSION.SDK_INT >= 33) Manifest.permission.READ_MEDIA_IMAGES else Manifest.permission.READ_EXTERNAL_STORAGE

    /** The plugin's permission alias to request on this Android version. */
    val alias: String
        get() = when {
            Build.VERSION.SDK_INT >= 34 -> "photos"
            Build.VERSION.SDK_INT >= 33 -> "photos13"
            else -> "storage"
        }

    fun allowed(ctx: Context): Boolean =
        ContextCompat.checkSelfPermission(ctx, READ) == PackageManager.PERMISSION_GRANTED

    /** Android 14+: only some photos were allowed ("Select photos"), so counts would be wrong. */
    fun partial(ctx: Context): Boolean =
        Build.VERSION.SDK_INT >= 34 && !allowed(ctx) &&
            ContextCompat.checkSelfPermission(ctx, Manifest.permission.READ_MEDIA_VISUAL_USER_SELECTED) == PackageManager.PERMISSION_GRANTED

    /** Apps that open for the camera intents (the manifest's `<queries>` makes them visible). */
    private fun cameraApps(ctx: Context): List<String> =
        listOf(MediaStore.INTENT_ACTION_STILL_IMAGE_CAMERA, MediaStore.ACTION_IMAGE_CAPTURE)
            .flatMap { ctx.packageManager.queryIntentActivities(Intent(it), 0) }
            .map { it.activityInfo.packageName }
            .distinct()

    /** When each camera photo since [start] (epoch ms) was taken, oldest first. */
    private fun takenSince(ctx: Context, start: Long): List<Long> {
        val taken = MediaStore.Images.ImageColumns.DATE_TAKEN
        val added = MediaStore.Images.ImageColumns.DATE_ADDED
        // Android 10+ records the saving app; earlier versions only have the file path. The app is
        // checked here, not in the query: MediaProvider matches nothing when an app filters on it.
        val modern = Build.VERSION.SDK_INT >= 29
        @Suppress("DEPRECATION")
        val path = if (modern) MediaStore.Images.ImageColumns.RELATIVE_PATH else MediaStore.Images.ImageColumns.DATA
        val owner = if (modern) MediaStore.MediaColumns.OWNER_PACKAGE_NAME else path
        val cameras = if (modern) cameraApps(ctx).toSet() else emptySet()
        val dcim = if (modern) "DCIM/" else "/DCIM/"
        val now = System.currentTimeMillis()
        val out = ArrayList<Long>()
        ctx.contentResolver.query(
            MediaStore.Images.Media.EXTERNAL_CONTENT_URI,
            arrayOf(taken, added, path, owner),
            "$path NOT LIKE ? AND ($taken >= ? OR ($taken IS NULL AND $added >= ?))",
            arrayOf("%Screenshot%", start.toString(), (start / 1000).toString()),
            null,
        )?.use { c ->
            while (c.moveToNext()) {
                val folder = c.getString(2) ?: ""
                val camera = (if (modern) folder.startsWith(dcim) else folder.contains(dcim)) || c.getString(3) in cameras
                if (!camera) continue
                // Without a taken time (no camera metadata), when it was saved.
                val ms = if (!c.isNull(0) && c.getLong(0) > 0) c.getLong(0) else c.getLong(1) * 1000
                // A clock that was wrong when the photo was taken.
                if (ms in start..now + 3_600_000) out += ms
            }
        }
        out.sort()
        Log.i("rpg", "photos: ${out.size} since ${Instant.ofEpochMilli(start)} (cameras: ${cameras.joinToString()})")
        return out
    }

    /**
     * Camera photos for the last [days] days, today included, and the days themselves:
     * `{log: [{id, date, offsetSeconds, takenMillis}], daily: [{date, offsetSeconds}]}`, oldest
     * first, `daily` with every day. A photo's id is its taken time, so a library rescan (which
     * renumbers rows) doesn't record it twice. Every file is listed: rpg-mobile groups bursts.
     */
    fun scan(ctx: Context, days: Int): JSONObject {
        val zone = ZoneId.systemDefault()
        val today = LocalDate.now(zone)
        val first = today.minusDays((days.coerceAtLeast(1) - 1).toLong())
        val start = first.atStartOfDay(zone).toInstant().toEpochMilli()
        val log = JSONArray()
        for (ms in takenSince(ctx, start)) {
            val at = Instant.ofEpochMilli(ms)
            val date = at.atZone(zone).toLocalDate()
            log.put(
                JSONObject()
                    .put("id", ms.toString())
                    .put("date", date.toString())
                    .put("offsetSeconds", zone.rules.getOffset(at).totalSeconds)
                    .put("takenMillis", ms),
            )
        }
        val daily = JSONArray()
        var d = first
        while (!d.isAfter(today)) {
            daily.put(
                JSONObject()
                    .put("date", d.toString())
                    .put("offsetSeconds", zone.rules.getOffset(d.atStartOfDay(zone).toInstant()).totalSeconds),
            )
            d = d.plusDays(1)
        }
        return JSONObject().put("log", log).put("daily", daily)
    }
}
