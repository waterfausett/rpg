package dev.rpg.phone

import android.content.Context
import android.content.Intent
import androidx.core.content.ContextCompat
import androidx.work.Data
import androidx.work.ExistingPeriodicWorkPolicy
import androidx.work.ExistingWorkPolicy
import androidx.work.OneTimeWorkRequestBuilder
import androidx.work.PeriodicWorkRequestBuilder
import androidx.work.WorkManager
import java.util.concurrent.TimeUnit

/**
 * Background sync in both modes: a periodic job (Android's minimum, 15 minutes, deferred while
 * the phone sleeps and run soon after it wakes), plus, in `service` mode, [UnlockService].
 */
object Background {
    private const val PERIODIC = "rpg-sync"
    private const val PRESENT = "rpg-present"

    /** Schedules the periodic job (kept if already scheduled) and starts or stops the service. */
    fun apply(ctx: Context) {
        WorkManager.getInstance(ctx).enqueueUniquePeriodicWork(
            PERIODIC,
            ExistingPeriodicWorkPolicy.KEEP,
            PeriodicWorkRequestBuilder<SyncWorker>(15, TimeUnit.MINUTES).build(),
        )
        Places.watch(ctx)
        Motion.watch(ctx)
        val service = Intent(ctx, UnlockService::class.java)
        if (Prefs.mode(ctx) == Prefs.SERVICE) {
            ContextCompat.startForegroundService(ctx, service)
        } else {
            ctx.stopService(service)
        }
    }

    /** Scheduled mode, screen locked: check again in about a minute. */
    fun retryPresentSoon(ctx: Context) {
        WorkManager.getInstance(ctx).enqueueUniqueWork(
            PRESENT,
            ExistingWorkPolicy.REPLACE,
            OneTimeWorkRequestBuilder<SyncWorker>()
                .setInitialDelay(1, TimeUnit.MINUTES)
                .setInputData(Data.Builder().putBoolean(SyncWorker.PRESENT_ONLY, true).build())
                .build(),
        )
    }
}
