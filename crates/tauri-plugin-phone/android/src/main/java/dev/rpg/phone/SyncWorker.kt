package dev.rpg.phone

import android.content.Context
import android.util.Log
import androidx.work.CoroutineWorker
import androidx.work.WorkerParameters

/** The periodic background sync, and (with [PRESENT_ONLY]) the "still locked?" re-check. */
class SyncWorker(ctx: Context, params: WorkerParameters) : CoroutineWorker(ctx, params) {
    companion object {
        const val PRESENT_ONLY = "present_only"
    }

    override suspend fun doWork(): Result {
        if (!inputData.getBoolean(PRESENT_ONLY, false)) {
            try {
                Sync.run(applicationContext)
            } catch (e: Exception) {
                // Banners already queued still get shown below; the next run tries the sync again.
                Log.w("rpg", "background sync failed: ${e.message}")
            }
        }
        Presenter.flush(applicationContext)
        return Result.success()
    }
}
