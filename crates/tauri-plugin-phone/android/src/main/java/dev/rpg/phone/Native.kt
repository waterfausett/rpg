package dev.rpg.phone

import android.content.Context

/**
 * The engine, called straight from Kotlin for background sync, when Tauri isn't running.
 * Implemented in rpg-mobile's `jni_bridge.rs`.
 */
object Native {
    init {
        // The app's Rust library (rpg-mobile's `[lib] name`). Loading it again in a process
        // where Tauri already did is a no-op.
        System.loadLibrary("rpg_mobile_lib")
    }

    /**
     * Records the finished days in [dataJson] (`DailyData`, see [Sync.collect]) under [home] and
     * returns the `SyncReport` as JSON, or `{"error": "..."}`.
     */
    external fun recordDays(home: String, dataJson: String): String

    /** Accepts or passes (`accept` / `pass`) the waiting quest offer under [home]; returns
     *  `{"ok": true, "broke": bool}` (whether passing broke the chain) or `{"error": "..."}`. */
    external fun questAction(home: String, action: String): String

    /** The app's `app_data_dir()`, which the app reports on every start (see `startBackground`);
     *  Tauri's Android data dir before that. */
    fun home(ctx: Context): String = Prefs.home(ctx) ?: ctx.dataDir.absolutePath
}
