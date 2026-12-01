package labs.ozma.android.input

import labs.ozma.android.ffi.OzmaNative
import org.json.JSONObject

enum class PointerMode(val wireValue: String) {
    DIRECT_TOUCH("direct_touch"),
    TRACKPAD("trackpad"),
    VIEW_ONLY("view_only"),
}

enum class TouchAction(val wireValue: String) {
    DOWN("down"),
    MOVE("move"),
    UP("up"),
    CANCEL("cancel"),
    SCROLL("scroll"),
}

/**
 * Bitflags matching `ozma_protocol::input::KeyModifiers`.
 */
object StickyModifierBits {
    const val CTRL: Int = 0x01
    const val SHIFT: Int = 0x02
    const val ALT: Int = 0x04
    const val SUPER: Int = 0x08
}

/**
 * USB HID boot keyboard usage codes for common KVM/BIOS macros.
 */
object HidKeyCodes {
    const val ESCAPE: Int = 0x29
    const val TAB: Int = 0x2B
    const val F1: Int = 0x3A
    const val F2: Int = 0x3B
    const val F12: Int = 0x45
    const val DELETE: Int = 0x4C
    const val LEFT_CTRL: Int = 0xE0
    const val LEFT_ALT: Int = 0xE2
}

data class KeyMacroEvent(
    val code: Int,
    val down: Boolean,
    val modifiers: Int = 0,
)

/**
 * Manages KVM pointer mode (`DirectTouch`, `Trackpad`, `ViewOnly`), sticky toolbar modifiers,
 * and BIOS/KVM macros, delegating touch translation to [OzmaNative.translateTouchSafe].
 */
class KvmInputController(
    var pointerMode: PointerMode = PointerMode.DIRECT_TOUCH,
    var trackpadSensitivity: Float = 1.0f,
) {
    var stickyModifiers: Int = 0
        private set

    fun toggleModifier(bit: Int) {
        stickyModifiers = stickyModifiers xor bit
    }

    fun clearModifiers() {
        stickyModifiers = 0
    }

    fun isModifierActive(bit: Int): Boolean = (stickyModifiers and bit) != 0

    fun translateTouch(
        action: TouchAction,
        x: Float,
        y: Float,
        targetWidth: Int,
        targetHeight: Int,
        pointerCount: Int = 1,
        displayId: String? = null,
        button: String = "left",
    ): Result<List<JSONObject>> {
        if (pointerMode == PointerMode.VIEW_ONLY) {
            return Result.success(emptyList())
        }

        val req = JSONObject()
            .put("mode", pointerMode.wireValue)
            .put("target_width", targetWidth.coerceAtLeast(1))
            .put("target_height", targetHeight.coerceAtLeast(1))
            .put("trackpad_sensitivity", trackpadSensitivity.toDouble())
            .apply {
                if (displayId != null) put("display_id", displayId)
            }
            .put(
                "event",
                JSONObject()
                    .put("action", action.wireValue)
                    .put("x", x.toDouble())
                    .put("y", y.toDouble())
                    .put("pointer_count", pointerCount)
                    .put("button", button),
            )

        return OzmaNative.translateTouchSafe(req.toString())
    }

    /** Generates a press+release sequence for a key with active sticky modifiers, then clears sticky state. */
    fun buildKeyTap(hidCode: Int): List<KeyMacroEvent> {
        if (pointerMode == PointerMode.VIEW_ONLY) return emptyList()
        val mods = stickyModifiers
        clearModifiers()
        return listOf(
            KeyMacroEvent(code = hidCode, down = true, modifiers = mods),
            KeyMacroEvent(code = hidCode, down = false, modifiers = mods),
        )
    }

    fun buildCtrlAltDel(): List<KeyMacroEvent> {
        if (pointerMode == PointerMode.VIEW_ONLY) return emptyList()
        val mods = StickyModifierBits.CTRL or StickyModifierBits.ALT
        return listOf(
            KeyMacroEvent(HidKeyCodes.LEFT_CTRL, down = true, modifiers = mods),
            KeyMacroEvent(HidKeyCodes.LEFT_ALT, down = true, modifiers = mods),
            KeyMacroEvent(HidKeyCodes.DELETE, down = true, modifiers = mods),
            KeyMacroEvent(HidKeyCodes.DELETE, down = false, modifiers = mods),
            KeyMacroEvent(HidKeyCodes.LEFT_ALT, down = false, modifiers = 0),
            KeyMacroEvent(HidKeyCodes.LEFT_CTRL, down = false, modifiers = 0),
        )
    }

    fun buildEnterBios(): List<KeyMacroEvent> = buildKeyTap(HidKeyCodes.F2)

    fun buildFunctionKey(n: Int): List<KeyMacroEvent> {
        require(n in 1..12) { "Function key must be F1..F12, got F$n" }
        return buildKeyTap(HidKeyCodes.F1 + (n - 1))
    }
}
