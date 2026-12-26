package labs.ozma.libraryfixture

import android.app.Activity
import android.app.Instrumentation
import android.content.Intent
import android.os.Bundle
import android.os.SystemClock
import android.view.View
import android.view.ViewGroup
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.requiredSize
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.ViewRootForTest
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.semantics.SemanticsNode
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.semantics.getOrNull
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.dp
import java.util.concurrent.CountDownLatch
import java.util.concurrent.FutureTask
import java.util.concurrent.TimeUnit

/** Dedicated test-only activity, independent of the Android app manifest and navigation. */
class LibraryFixtureActivity : ComponentActivity() {
    internal val firstLayout = CountDownLatch(1)
    internal val fixture = LibraryFixture()
    private var screen by mutableStateOf(fixture.state)

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val width = intent.getIntExtra("widthDp", 360)
        require(width == 360 || width == 840)
        setContent {
            MaterialTheme {
                BoxWithConstraints(Modifier.fillMaxSize()) {
                    // Fit the two fixed logical viewports in the available test window.
                    val scale = minOf(constraints.maxWidth.toFloat() / width, constraints.maxHeight / 900f)
                    if (scale > 0) CompositionLocalProvider(LocalDensity provides Density(scale, 1f)) {
                        MediaLibraryScreen(screen, { action ->
                            fixture.dispatch(action)
                            screen = fixture.state
                        }, Modifier.requiredSize(width.dp, 900.dp).onGloballyPositioned { coordinates ->
                            if (coordinates.isAttached && coordinates.size.width > 0 && coordinates.size.height > 0) {
                                firstLayout.countDown()
                            }
                        })
                    }
                }
            }
        }
    }

    internal fun startFixture() {
        fixture.start()
        screen = fixture.state
    }
}

/** Platform Instrumentation directly drives Compose semantics; no AndroidX test runner needed. */
class LibraryInstrumentation : Instrumentation() {
    override fun onCreate(arguments: Bundle?) {
        super.onCreate(arguments)
        start()
    }

    override fun onStart() {
        val result = Bundle()
        var passed = true
        for (width in listOf(360, 840)) {
            try {
                val intent = Intent(targetContext, LibraryFixtureActivity::class.java)
                    .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK)
                    .putExtra("widthDp", width)
                val activity = startActivitySync(intent) as LibraryFixtureActivity
                try {
                    exercise(activity, width)
                    result.putString("${width}dp", "passed")
                } finally {
                    main { activity.finish() }
                }
            } catch (failure: Throwable) {
                passed = false
                result.putString("${width}dp", failure.stackTraceToString().take(4000))
            }
        }
        finish(if (passed) Activity.RESULT_OK else Activity.RESULT_CANCELED, result)
    }

    private fun <T> main(block: () -> T): T {
        val task = FutureTask(block)
        runOnMainSync(task)
        return task.get()
    }

    private fun findRoot(view: View): ViewRootForTest? {
        if (view is ViewRootForTest) return view
        if (view is ViewGroup) for (i in 0 until view.childCount) {
            findRoot(view.getChildAt(i))?.let { return it }
        }
        return null
    }

    private fun SemanticsNode.flatten(): List<SemanticsNode> = listOf(this) + children.flatMap { it.flatten() }
    private fun SemanticsNode.hasText(value: String) =
        config.getOrNull(SemanticsProperties.Text)?.any { it.text == value } == true

    private fun exercise(activity: LibraryFixtureActivity, width: Int) {
        fun await(description: String, condition: (List<SemanticsNode>) -> Boolean) {
            val deadline = SystemClock.uptimeMillis() + 5_000
            while (SystemClock.uptimeMillis() < deadline) {
                if (main {
                        val root = findRoot(activity.window.decorView) ?: return@main false
                        if (root.hasPendingMeasureOrLayout) return@main false
                        condition(root.semanticsOwner.rootSemanticsNode.flatten())
                    }) return
                SystemClock.sleep(16)
            }
            error("$width dp: $description")
        }

        fun click(label: String, index: Int = 0) {
            await("click $label at $index") { nodes ->
                val node = nodes.filter { it.hasText(label) && SemanticsActions.OnClick in it.config }
                    .getOrNull(index) ?: return@await false
                if (SemanticsProperties.Disabled in node.config || node.boundsInRoot.isEmpty) return@await false
                check(node.config[SemanticsActions.OnClick].action?.invoke() == true)
                true
            }
        }

        fun selectedCard(label: String, id: String) {
            val expected = MediaCatalogKey("fixture", "fixture-provider", id)
            await("selected episode: $label") { nodes ->
                val selected = nodes.singleOrNull {
                    it.config.getOrNull(SemanticsProperties.Role) == Role.RadioButton &&
                        it.config.getOrNull(SemanticsProperties.Selected) == true
                }
                selected != null && selected.hasText(label) && !selected.boundsInRoot.isEmpty &&
                    activity.fixture.state.selectedEpisode == expected &&
                    activity.fixture.actions.filterIsInstance<LibraryAction.SelectEpisode>().lastOrNull()?.key == expected
            }
        }

        // Activity launch can return before the first Compose layout on a cold emulator.
        check(activity.firstLayout.await(8, TimeUnit.SECONDS)) { "$width dp: first library layout unavailable" }
        var initial = "no settled semantics tree"
        try {
            await("missing viewer with no actionable controls") { nodes ->
                val required = nodes.any { it.hasText("Viewer access required") }
                val heading = nodes.any { it.hasText("Media library") && SemanticsProperties.Heading in it.config }
                val actions = nodes.count { SemanticsActions.OnClick in it.config }
                initial = "required=$required heading=$heading actions=$actions"
                required && heading && actions == 0
            }
        } catch (failure: IllegalStateException) {
            throw IllegalStateException("${failure.message}; $initial", failure)
        }
        main { activity.startFixture() }
        await("empty movies and disabled blank search") { nodes ->
            nodes.any { it.hasText("No titles in this section.") } &&
                nodes.any { it.hasText("Search") && SemanticsProperties.Disabled in it.config }
        }
        await("enter Unicode query") { nodes ->
            val edit = nodes.singleOrNull { SemanticsActions.SetText in it.config } ?: return@await false
            check(edit.config[SemanticsActions.SetText].action?.invoke(AnnotatedString("星")) == true)
            true
        }
        click("Search")
        await("empty search") { nodes ->
            nodes.any { it.hasText("Results for “星”") } && nodes.any { it.hasText("No matching titles.") }
        }
        click("Shows")
        // Use the same main-thread snapshot for the announcement and click. A
        // label may appear before its button has been placed in the lazy grid.
        fun tryRetry(nodes: List<SemanticsNode>): Boolean {
            val footer = nodes.singleOrNull {
                it.config.getOrNull(SemanticsProperties.LiveRegion) == LiveRegionMode.Polite &&
                    it.flatten().any { child -> child.hasText("Could not load this page.") }
            } ?: return false
            val button = footer.flatten().singleOrNull {
                it.hasText("Retry") && SemanticsActions.OnClick in it.config &&
                    SemanticsProperties.Disabled !in it.config && !it.boundsInRoot.isEmpty
            } ?: return false
            val invoke = button.config[SemanticsActions.OnClick].action ?: return false
            check(invoke())
            return true
        }
        var retried = false
        await("retryable error in polite live region") { nodes ->
            val announced = nodes.any { it.hasText("Could not load this page.") } && nodes.any {
                it.config.getOrNull(SemanticsProperties.LiveRegion) == LiveRegionMode.Polite &&
                    it.flatten().any { child -> child.hasText("Retry") }
            }
            if (announced) retried = tryRetry(nodes)
            announced
        }
        if (!retried) await("click Retry in polite error footer") { nodes ->
            tryRetry(nodes)
        }
        await("same-name shows in the expected column layout") { nodes ->
            val titles = nodes.filter { it.hasText("Orbit") }.map { it.boundsInRoot }
            if (titles.size != 2 || titles.any { it.isEmpty }) return@await false
            val (a, b) = titles
            if (width == 360) a.left == b.left && a.bottom <= b.top else a.top == b.top &&
                (a.right <= b.left || b.right <= a.left)
        }
        click("View episodes")
        await("first episode page") { nodes ->
            nodes.any { it.hasText("Season 1") && SemanticsProperties.Heading in it.config } &&
                nodes.count { it.config.getOrNull(SemanticsProperties.Role) == Role.RadioButton &&
                    it.config.getOrNull(SemanticsProperties.Selected) == false } == 2 &&
                nodes.any { it.hasText("Load more") } && nodes.count { it.hasText("Echo") } == 1
        }
        click("Finale")
        selectedCard("Finale", "ten")
        click("Load more")
        await("two distinct editions before episode ten, no further page") { nodes ->
            val cards = nodes.filter { it.hasText("Echo") || it.hasText("Finale") }
            cards.map { if (it.hasText("Echo")) 2 else 10 } == listOf(2, 2, 10) &&
                cards.all { !it.boundsInRoot.isEmpty } &&
                nodes.any { it.hasText("episode · Entry 1 of 2") } && nodes.any { it.hasText("episode · Entry 2 of 2") } &&
                nodes.count { it.hasText("Orbit · Season 1 · Episode 2") } == 2 &&
                nodes.any { it.hasText("Orbit · Season 1 · Episode 10") } &&
                nodes.none { it.hasText("Other show") || it.hasText("Load more") || it.hasText("Play") }
        }
        main {
            check(activity.fixture.state.items.map { it.key.providerItemId } == listOf("edition-a", "edition-b", "ten"))
            check(activity.fixture.actions.count { it == LibraryAction.More } == 1)
        }
        // Finale moved from second to third when the other edition arrived.
        selectedCard("Finale", "ten")
        click("episode · Entry 1 of 2")
        selectedCard("episode · Entry 1 of 2", "edition-a")
        click("episode · Entry 2 of 2")
        selectedCard("episode · Entry 2 of 2", "edition-b")
        click("Back to results")
        await("restored show list") { nodes -> nodes.count { it.hasText("Orbit") } == 2 }
        main { check(activity.fixture.state.selectedEpisode == null) }
        click("View episodes", 1)
        await("second same-name show has a partial page, not an empty result") { nodes ->
            nodes.any { it.hasText("Load more") } && nodes.none {
                it.hasText("Echo") || it.hasText("No linked episodes in this catalog.")
            }
        }
        click("Load more")
        await("second show has only its linked episode") { nodes ->
            nodes.count { it.hasText("Other show") && it.config.getOrNull(SemanticsProperties.Selected) == false } == 1 &&
                nodes.none { it.hasText("Echo") || it.hasText("Finale") || it.hasText("Load more") }
        }
        main { check(activity.fixture.state.selectedEpisode == null) }
        click("Other show")
        selectedCard("Other show", "unrelated")
        click("Back to results")
        await("selection cleared on return") { nodes ->
            activity.fixture.state.selectedEpisode == null && nodes.count { it.hasText("Orbit") } == 2
        }
    }
}
