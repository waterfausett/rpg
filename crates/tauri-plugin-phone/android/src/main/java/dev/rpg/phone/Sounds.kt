package dev.rpg.phone

import android.app.NotificationManager
import android.content.Context
import android.media.AudioAttributes
import android.media.AudioManager
import android.media.MediaPlayer
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.VibrationEffect
import android.os.Vibrator
import android.os.VibratorManager
import android.util.Log
import java.io.File

/**
 * Banner sounds and buzz. rpg-mobile picks the file (from `config/sounds/`, like the desktop
 * app) and the volume; this plays it, one at a time, and vibrates. Like a notification: sound
 * only with the ringer on, a buzz with the ringer on or on vibrate, and neither on silent or
 * Do Not Disturb. A preview from Settings plays anyway, at the media volume, without a buzz.
 *
 * Android 15+ mutes an app's sound about a second in unless the app is on screen or runs a
 * foreground service started while it was (the "Always on" background mode). A banner drawn
 * over another app doesn't count, so in the "Every 15 min" mode longer sounds get cut off.
 */
object Sounds {
    private val main = Handler(Looper.getMainLooper())
    private var player: MediaPlayer? = null

    /** After a sound ends, how long the player is kept: Bluetooth headphones play behind the
     *  phone, and releasing at once cuts off their last moment. */
    private const val TAIL_MS = 1500L

    private val ATTRS = AudioAttributes.Builder()
        .setUsage(AudioAttributes.USAGE_NOTIFICATION_EVENT)
        .setContentType(AudioAttributes.CONTENT_TYPE_SONIFICATION)
        .build()

    private fun dnd(ctx: Context): Boolean {
        val filter = ctx.getSystemService(NotificationManager::class.java).currentInterruptionFilter
        return filter != NotificationManager.INTERRUPTION_FILTER_ALL && filter != NotificationManager.INTERRUPTION_FILTER_UNKNOWN
    }

    private fun ringer(ctx: Context): Int = ctx.getSystemService(AudioManager::class.java).ringerMode

    /** Ringer on and Do Not Disturb off. */
    fun allowed(ctx: Context): Boolean = ringer(ctx) == AudioManager.RINGER_MODE_NORMAL && !dnd(ctx)

    /**
     * A banner arriving: a short double buzz and [path]'s sound at [volume] (0 to 1), as the
     * ringer and Do Not Disturb allow. An empty [path] just buzzes.
     */
    fun alert(ctx: Context, path: String, volume: Float) {
        if (dnd(ctx)) {
            Log.i("rpg", "banner alert skipped: Do Not Disturb")
            return
        }
        if (ringer(ctx) == AudioManager.RINGER_MODE_SILENT) return
        buzz(ctx)
        if (ringer(ctx) == AudioManager.RINGER_MODE_NORMAL) play(ctx, path, volume)
    }

    private fun buzz(ctx: Context) {
        val vibrator = if (Build.VERSION.SDK_INT >= 31) {
            ctx.getSystemService(VibratorManager::class.java)?.defaultVibrator
        } else {
            @Suppress("DEPRECATION")
            ctx.getSystemService(Vibrator::class.java)
        }
        if (vibrator?.hasVibrator() != true) return
        try {
            vibrator.vibrate(VibrationEffect.createWaveform(longArrayOf(0, 60, 90, 120), -1), ATTRS)
        } catch (e: Exception) {
            Log.w("rpg", "vibrate failed: ${e.message}")
        }
    }

    /** Plays [path] at [volume] (0 to 1), stopping whatever was playing. False when there's no file. */
    fun play(ctx: Context, path: String, volume: Float, preview: Boolean = false): Boolean {
        if (path.isEmpty() || !File(path).isFile) return false
        val v = volume.coerceIn(0f, 1f)
        main.post {
            stop()
            val attrs = if (preview) {
                AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_MEDIA)
                    .setContentType(AudioAttributes.CONTENT_TYPE_SONIFICATION)
                    .build()
            } else {
                ATTRS
            }
            val mp = MediaPlayer()
            player = mp
            try {
                mp.setAudioAttributes(attrs)
                mp.setDataSource(path)
                mp.setVolume(v, v)
                mp.setOnCompletionListener { finished -> main.postDelayed({ if (player === finished) stop() }, TAIL_MS) }
                mp.setOnErrorListener { p, what, extra ->
                    Log.w("rpg", "sound $path failed: $what/$extra")
                    if (player === p) stop() else p.release()
                    true
                }
                // A short local file: preparing here is quick, and it starts without the extra
                // round trip of prepareAsync.
                mp.prepare()
                mp.start()
            } catch (e: Exception) {
                Log.w("rpg", "sound $path failed: ${e.message}")
                stop()
            }
        }
        return true
    }

    private fun stop() {
        player?.let {
            runCatching { it.stop() }
            it.release()
        }
        player = null
    }
}
