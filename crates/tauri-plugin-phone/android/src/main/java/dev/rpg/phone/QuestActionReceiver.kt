package dev.rpg.phone

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.util.Log
import org.json.JSONObject

/**
 * The quest offer notification's Accept and Pass buttons. Answers through the engine directly
 * (rpg may not be running), then swaps the offer for a short note saying what happened.
 */
class QuestActionReceiver : BroadcastReceiver() {
    companion object {
        const val ACCEPT = "dev.rpg.phone.QUEST_ACCEPT"
        const val PASS = "dev.rpg.phone.QUEST_PASS"
        const val NAME = "name"
    }

    override fun onReceive(context: Context, intent: Intent) {
        val action = when (intent.action) {
            ACCEPT -> "accept"
            PASS -> "pass"
            else -> return
        }
        val name = intent.getStringExtra(NAME).orEmpty()
        val ctx = context.applicationContext
        val pending = goAsync()
        Thread {
            try {
                val r = try {
                    JSONObject(Native.questAction(Native.home(ctx), action))
                } catch (e: Exception) {
                    JSONObject().put("error", e.message ?: e.toString())
                }
                val (title, text) = when {
                    r.has("error") -> "Couldn't ${if (action == "accept") "accept" else "pass"} the quest" to
                        "${r.getString("error").replaceFirstChar { it.uppercase() }}. Open rpg to check."
                    action == "accept" -> "Quest accepted: $name" to "Today's record decides it. Progress is on the Quests page."
                    r.optBoolean("broke") -> "Passed: $name" to "That broke your quest chain."
                    else -> "Passed: $name" to "Another offer may come tomorrow."
                }
                Log.i("rpg", "quest $action from the notification: $r")
                Notifications.questAnswered(ctx, title, text)
                if (action == "accept" && !r.has("error")) Notifications.showQuest(ctx, r.optJSONObject("active"))
            } finally {
                pending.finish()
            }
        }.start()
    }
}
