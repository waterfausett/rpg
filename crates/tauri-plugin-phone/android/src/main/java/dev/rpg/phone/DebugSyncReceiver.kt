package dev.rpg.phone

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import androidx.work.OneTimeWorkRequestBuilder
import androidx.work.WorkManager

/**
 * Debug builds only (declared in `src/debug/AndroidManifest.xml`): runs a background sync now,
 * exactly as the periodic job would, for testing on a device:
 * `adb shell am broadcast -n dev.rpg.mobile/dev.rpg.phone.DebugSyncReceiver`
 */
class DebugSyncReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (!Health.debuggable(context)) return
        WorkManager.getInstance(context).enqueue(OneTimeWorkRequestBuilder<SyncWorker>().build())
    }
}
