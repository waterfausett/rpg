package dev.rpg.phone

import android.content.Context
import android.content.Intent
import android.graphics.Color
import android.graphics.PixelFormat
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.os.Handler
import android.os.Looper
import android.util.Log
import android.util.TypedValue
import android.view.Gravity
import android.view.View
import android.view.WindowManager
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.TextView

/**
 * The gold unlock banner, drawn over other apps (needs "Display over other apps"). One at a
 * time from the top of the screen; each stays 5 seconds, a tap opens rpg.
 */
object BannerOverlay {
    private const val SHOW_MS = 5000L
    private val main = Handler(Looper.getMainLooper())
    private val pending = ArrayDeque<Banner>()
    private var showing = false

    private const val GOLD = 0xFFFFC83D.toInt()
    private const val TEXT = 0xFFFFF3CF.toInt()
    private val TIERS = mapOf(
        "bronze" to 0xFFCD7F32.toInt(),
        "silver" to 0xFFC0C8D0.toInt(),
        "gold" to GOLD,
        "platinum" to 0xFFCFE8FF.toInt(),
        "legendary" to 0xFFC77DFF.toInt(),
        "celestial" to 0xFF7DF3FF.toInt(),
    )

    fun show(ctx: Context, banners: List<Banner>) {
        if (banners.isEmpty()) return
        val app = ctx.applicationContext
        main.post {
            pending.addAll(banners)
            if (!showing) next(app)
        }
    }

    private fun dp(ctx: Context, v: Float): Int =
        TypedValue.applyDimension(TypedValue.COMPLEX_UNIT_DIP, v, ctx.resources.displayMetrics).toInt()

    private fun next(ctx: Context) {
        val banner = pending.removeFirstOrNull()
        if (banner == null) {
            showing = false
            return
        }
        showing = true
        val wm = ctx.getSystemService(WindowManager::class.java)
        val view = build(ctx, banner)
        val lp = WindowManager.LayoutParams(
            WindowManager.LayoutParams.MATCH_PARENT,
            WindowManager.LayoutParams.WRAP_CONTENT,
            WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY,
            WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE or WindowManager.LayoutParams.FLAG_LAYOUT_IN_SCREEN,
            PixelFormat.TRANSLUCENT,
        ).apply {
            gravity = Gravity.TOP
            y = dp(ctx, 36f)
        }
        try {
            wm.addView(view, lp)
            Log.i("rpg", "banner shown: ${banner.title}")
            Sounds.alert(ctx, banner.sound, banner.volume)
        } catch (e: Exception) {
            Log.w("rpg", "banner failed, posting notifications: ${e.message}")
            // Permission revoked since the check: fall back to a notification.
            Notifications.post(ctx, listOf(banner) + pending.toList())
            pending.clear()
            showing = false
            return
        }
        view.translationY = -dp(ctx, 140f).toFloat()
        view.alpha = 0f
        view.animate().translationY(0f).alpha(1f).setDuration(380).start()

        var gone = false
        val dismiss = Runnable {
            if (gone) return@Runnable
            gone = true
            view.animate().translationY(-dp(ctx, 140f).toFloat()).alpha(0f).setDuration(260).withEndAction {
                runCatching { wm.removeView(view) }
                next(ctx)
            }.start()
        }
        view.setOnClickListener {
            ctx.packageManager.getLaunchIntentForPackage(ctx.packageName)?.let {
                it.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                ctx.startActivity(it)
            }
            main.removeCallbacks(dismiss)
            dismiss.run()
        }
        main.postDelayed(dismiss, SHOW_MS)
    }

    private fun build(ctx: Context, b: Banner): View {
        val tierColor = TIERS[b.tier] ?: GOLD
        val card = LinearLayout(ctx).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER_HORIZONTAL
            val pad = dp(ctx, 18f)
            setPadding(pad, dp(ctx, 16f), pad, dp(ctx, 14f))
            background = GradientDrawable(
                GradientDrawable.Orientation.TOP_BOTTOM,
                intArrayOf(0xFF2A1D06.toInt(), 0xFF140E00.toInt()),
            ).apply {
                cornerRadius = dp(ctx, 16f).toFloat()
                setStroke(dp(ctx, 1f), GOLD)
            }
        }
        fun text(s: String, sp: Float, color: Int, bold: Boolean = false, serif: Boolean = false) =
            TextView(ctx).apply {
                text = s
                textSize = sp
                setTextColor(color)
                gravity = Gravity.CENTER
                typeface = Typeface.create(if (serif) Typeface.SERIF else Typeface.SANS_SERIF, if (bold) Typeface.BOLD else Typeface.NORMAL)
            }
        card.addView(text(b.tier.uppercase(), 12f, tierColor, bold = true).apply { letterSpacing = 0.22f })
        card.addView(
            text(b.title, 26f, GOLD, bold = true, serif = true).apply {
                setShadowLayer(dp(ctx, 10f).toFloat(), 0f, 0f, 0x88FFC83D.toInt())
                setPadding(0, dp(ctx, 2f), 0, dp(ctx, 6f))
            },
        )
        if (b.text.isNotEmpty()) card.addView(text(b.text, 15f, TEXT))
        if (b.xp > 0) card.addView(text("+%,d exp".format(b.xp), 15f, GOLD, bold = true).apply { setPadding(0, dp(ctx, 8f), 0, 0) })

        return FrameLayout(ctx).apply {
            val side = dp(ctx, 16f)
            setPadding(side, dp(ctx, 4f), side, dp(ctx, 16f))
            setBackgroundColor(Color.TRANSPARENT)
            addView(card)
        }
    }
}
