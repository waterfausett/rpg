package dev.rpg.phone

import kotlin.random.Random

/**
 * The always-on notification's second line: a different quip on each unlock, some of them
 * using today's unlock count or the last achievement earned.
 */
object Quips {
    const val DEFAULT = "Not judging. Just keeping score."

    private val plain = listOf(
        DEFAULT,
        "We saw that.",
        "Your phone has never felt more supported.",
        "Go on. Unlock it again. We dare you.",
        "Still here. Still watching. Proud-ish.",
    )

    /** Lines for [unlocks] unlocks today; the count gets judgier as it climbs. */
    private fun counted(unlocks: Int): List<String> = when {
        unlocks <= 0 -> emptyList()
        unlocks >= 150 -> listOf(
            "Unlock #$unlocks. The phone would like a moment.",
            "$unlocks unlocks today. We've stopped being polite about it.",
        )
        unlocks >= 75 -> listOf(
            "$unlocks unlocks today. Okay, now we're judging a little.",
            "Unlock #$unlocks. Bold strategy.",
        )
        else -> listOf(
            "Unlock #$unlocks today. Not judging. Just keeping score.",
            "That's $unlocks unlocks today. We're counting so you don't have to.",
        )
    }

    private fun earned(achievement: String?): List<String> =
        if (achievement.isNullOrBlank()) emptyList()
        else listOf(
            "Last seen earning “$achievement”. Very cool. Very normal.",
            "“$achievement”. We'll never stop bringing it up.",
        )

    /** A line for now, never [previous] again when there's anything else to say. */
    fun pick(unlocks: Int, achievement: String?, previous: String?, random: Random = Random.Default): String {
        val all = plain + counted(unlocks) + earned(achievement)
        val fresh = all.filter { it != previous }.ifEmpty { all }
        return fresh[random.nextInt(fresh.size)]
    }
}
