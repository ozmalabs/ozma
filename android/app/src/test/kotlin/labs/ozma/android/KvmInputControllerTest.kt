package labs.ozma.android

import labs.ozma.android.input.HidKeyCodes
import labs.ozma.android.input.KvmInputController
import labs.ozma.android.input.PointerMode
import labs.ozma.android.input.StickyModifierBits
import labs.ozma.android.input.TouchAction
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class KvmInputControllerTest {

    @Test
    fun directTouchTranslatesToAbsolutePointerAndButton() {
        val controller = KvmInputController(PointerMode.DIRECT_TOUCH)
        val events = controller.translateTouch(
            action = TouchAction.DOWN,
            x = 0.5f,
            y = 0.5f,
            targetWidth = 1920,
            targetHeight = 1080,
            displayId = "disp-1",
        ).getOrThrow()

        assertEquals(2, events.size)
        assertEquals("pointer_absolute", events[0].getString("type"))
        assertEquals(960, events[0].getJSONObject("data").getInt("x"))
        assertEquals(540, events[0].getJSONObject("data").getInt("y"))
        assertEquals("button", events[1].getString("type"))
        assertTrue(events[1].getJSONObject("data").getBoolean("down"))
    }

    @Test
    fun viewOnlySuppressesTouchAndMacros() {
        val controller = KvmInputController(PointerMode.VIEW_ONLY)
        val touchEvents = controller.translateTouch(
            action = TouchAction.DOWN,
            x = 0.25f,
            y = 0.25f,
            targetWidth = 1280,
            targetHeight = 720,
        ).getOrThrow()

        assertTrue(touchEvents.isEmpty())
        assertTrue(controller.buildCtrlAltDel().isEmpty())
        assertTrue(controller.buildEnterBios().isEmpty())
    }

    @Test
    fun stickyModifiersApplyToNextKeyTapAndClear() {
        val controller = KvmInputController(PointerMode.DIRECT_TOUCH)
        controller.toggleModifier(StickyModifierBits.CTRL)
        controller.toggleModifier(StickyModifierBits.ALT)
        assertTrue(controller.isModifierActive(StickyModifierBits.CTRL))
        assertTrue(controller.isModifierActive(StickyModifierBits.ALT))

        val tap = controller.buildKeyTap(HidKeyCodes.TAB)
        assertEquals(2, tap.size)
        assertEquals(StickyModifierBits.CTRL or StickyModifierBits.ALT, tap[0].modifiers)
        assertFalse(controller.isModifierActive(StickyModifierBits.CTRL))
        assertEquals(0, controller.stickyModifiers)
    }

    @Test
    fun ctrlAltDelMacroEmitsSixBalancedEvents() {
        val controller = KvmInputController(PointerMode.TRACKPAD)
        val macro = controller.buildCtrlAltDel()
        assertEquals(6, macro.size)
        assertEquals(HidKeyCodes.LEFT_CTRL, macro[0].code)
        assertTrue(macro[0].down)
        assertEquals(HidKeyCodes.DELETE, macro[2].code)
        assertTrue(macro[2].down)
        assertEquals(HidKeyCodes.DELETE, macro[3].code)
        assertFalse(macro[3].down)
        assertEquals(HidKeyCodes.LEFT_CTRL, macro[5].code)
        assertFalse(macro[5].down)
    }
}
