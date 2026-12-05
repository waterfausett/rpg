package dev.rpg.phone

import android.app.Activity
import android.os.Bundle
import android.widget.TextView

/** The privacy explanation Health Connect links to from its permission screen. */
class PermissionsRationaleActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val pad = (24 * resources.displayMetrics.density).toInt()
        setContentView(TextView(this).apply {
            setPadding(pad, pad, pad, pad)
            textSize = 16f
            text = "rpg reads your daily step totals, sleep sessions and workouts (their type, time and " +
                "distance) from Health Connect to award exp and achievements. It reads nothing else, " +
                "and the numbers stay on this phone."
        })
    }
}
