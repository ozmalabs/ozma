package labs.ozma.libraryfixture

/** Closed vocabulary only. No window objects, names, titles, strings or exception messages in a sample. */
internal enum class FocusOwner { SUBTITLE, FIXTURE_OTHER, OUTSIDE_OR_NONE, UNKNOWN }

internal fun focusOwner(subtitle: Boolean?, others: List<Boolean?>, complete: Boolean): FocusOwner {
    if (!complete || subtitle == null || others.any { it == null }) return FocusOwner.UNKNOWN
    val count = others.count { it == true }
    return when {
        subtitle && count == 0 -> FocusOwner.SUBTITLE
        !subtitle && count == 1 -> FocusOwner.FIXTURE_OTHER
        !subtitle && count == 0 -> FocusOwner.OUTSIDE_OR_NONE
        else -> FocusOwner.UNKNOWN
    }
}

internal data class FocusSample(
    val elapsed: Long, val owner: FocusOwner, val keyguard: Boolean?, val locked: Boolean?,
    val interactive: Boolean?, val displayOn: Boolean?, val attached: Boolean, val visible: Boolean,
    val shown: Boolean, val surface: Boolean, val wide: Boolean, val focus: Boolean, val top: Boolean?,
    val ime: Boolean?,
) {
    fun report(): String {
        fun bit(value: Boolean?) = when (value) { true -> '1'; false -> '0'; null -> '?' }
        val flags = listOf(keyguard, locked, interactive, displayOn, attached, visible, shown,
            surface, wide, focus, top, ime).joinToString("") { bit(it).toString() }
        return "${elapsed.coerceIn(0, 8000)},${owner.name.lowercase()},$flags"
    }
}

/** One request per time slot, even on probe failure. No late catch-up bursts. */
internal class FocusSchedule {
    private var last = -1
    fun due(elapsed: Long): Boolean {
        val slot = when (elapsed) {
            in 750L..2999L -> 0
            in 3000L..5999L -> 1
            in 6000L..7499L -> 2
            else -> return false
        }
        if (slot <= last) return false
        last = slot
        return true
    }
}

internal fun focusReport(samples: List<FocusSample>): String =
    samples.take(3).joinToString(";") { it.report() }.ifEmpty { "unavailable" }
