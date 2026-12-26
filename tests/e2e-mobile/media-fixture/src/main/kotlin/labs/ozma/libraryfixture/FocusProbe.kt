package labs.ozma.libraryfixture

import android.app.KeyguardManager
import android.os.PowerManager
import android.os.SystemClock
import android.view.Display
import android.view.TextureView
import android.view.View
import android.view.WindowId
import android.view.WindowInsets
import android.view.inspector.WindowInspector
import java.util.concurrent.FutureTask

/** One outstanding worker at most. Never wait for Binder diagnostics on the readiness path. */
internal class FocusProbe {
    private val schedule = FocusSchedule()
    private val samples = mutableListOf<FocusSample>()
    @Volatile private var pending: FutureTask<FocusSample?>? = null

    private fun collect() {
        val task = pending ?: return
        if (!task.isDone) return
        pending = null
        try { task.get()?.let(samples::add) } catch (_: Exception) { /* no exception text */ }
    }

    // Main thread, exclusively during the existing unsuccessful window polls on API 35.
    fun observe(activity: SubtitleFixtureActivity, video: TextureView, caption: View, top: Boolean?, elapsed: Long) {
        collect()
        if (pending != null || !schedule.due(elapsed)) return
        try {
            val decor = activity.window.decorView
            val display = decor.display
            val roots = WindowInspector.getGlobalWindowViews()
            val bounded = roots.size <= 8
            val local = roots.take(8).filter { it.isAttachedToWindow && it.display?.displayId == display?.displayId }
            val complete = bounded && display != null && decor in local && roots.none { it.isAttachedToWindow && it.display == null }
            val own = decor.windowId
            val others = local.filter { it !== decor }.map { it.windowId }
            val app = activity.applicationContext
            val initial = FocusSample(elapsed, FocusOwner.UNKNOWN, null, null, null,
                display?.let { it.state == Display.STATE_ON }, decor.isAttachedToWindow,
                decor.windowVisibility == View.VISIBLE, caption.isShown, video.isAvailable, caption.width >= 320,
                activity.hasWindowFocus(), top, decor.rootWindowInsets?.isVisible(WindowInsets.Type.ime()))
            val started = SystemClock.elapsedRealtime()
            val task = FutureTask<FocusSample?> {
                fun withinBudget() = SystemClock.elapsedRealtime() - started < 350
                fun query(read: () -> Boolean?): Boolean? = try {
                    if (withinBudget()) read() else null
                } catch (_: Exception) { null }
                fun focused(id: WindowId?) = query { id?.isFocused }
                val owner = focusOwner(focused(own), others.map(::focused), complete)
                val keyguard = query { app.getSystemService(KeyguardManager::class.java)?.isKeyguardLocked }
                val locked = query { app.getSystemService(KeyguardManager::class.java)?.isDeviceLocked }
                val interactive = query { app.getSystemService(PowerManager::class.java)?.isInteractive }
                if (withinBudget()) initial.copy(owner = owner, keyguard = keyguard, locked = locked,
                    interactive = interactive) else null
            }
            pending = task
            Thread(task, "fixture-focus").apply { isDaemon = true; start() }
        } catch (_: Exception) { pending = null }
    }

    fun cancel() {
        pending?.cancel(true)
        pending = null
    }

    fun finish(): String {
        collect()
        cancel()
        return focusReport(samples)
    }
}
