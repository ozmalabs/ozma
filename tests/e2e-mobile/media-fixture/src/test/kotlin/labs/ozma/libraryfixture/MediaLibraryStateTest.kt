package labs.ozma.libraryfixture

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotSame
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test

class MediaLibraryStateTest {
    private val model = MediaLibraryModel()
    private val load get() = requireNotNull(model.pending)

    private fun row(id: String, type: String = "movie", series: String? = null, number: Int? = null) =
        JSONObject().put("principal_scope", "fixture").put("provider", "catalog")
            .put("provider_item_id", id).put("title", "Echo").put("media_type", type)
            .put("source_revision", "r1").put("freshness", "fresh")
            .put("metadata", JSONObject().put("SeriesId", series).put("ParentIndexNumber", 1).put("IndexNumber", number))

    private fun page(vararg rows: JSONObject, more: Boolean = false, revision: Int = 3) = load.query.parse(
        JSONObject().put("items", JSONArray(rows.toList())).put("principal_scope", "fixture")
            .put("snapshot_revision", revision).put("next_cursor", if (more) "next.page" else JSONObject.NULL).toString(),
    )

    @Test fun noViewerHasNoRequestAndClearsPriorContent() {
        model.act(LibraryAction.Browse(LibrarySection.Shows))
        model.act(LibraryAction.Retry)
        assertEquals(LibraryStatus.MissingViewer, model.state.status)
        assertNull(model.pending)
        model.startFixture()
        val old = load
        val response = page(row("a"))
        model.received(old, response)
        model.act(LibraryAction.Edit("private search"))
        model.clearViewer()
        model.received(old, response)
        assertEquals(MediaLibraryState(), model.state)
        assertNull(model.pending)
    }

    @Test fun browseToSearchIgnoresLatePagesAndShowsEmptyResult() {
        model.startFixture()
        assertEquals(LibraryStatus.Loading, model.state.status)
        val old = load
        val response = page(row("a"))
        for (invalid in listOf(" ", "🌍".repeat(201))) {
            model.act(LibraryAction.Edit(invalid))
            model.act(LibraryAction.Search)
            assertSame(old, load)
        }
        model.act(LibraryAction.Edit("  星 🌍  "))
        model.act(LibraryAction.Search)
        model.received(old, response)
        model.failed(old)
        assertEquals("Results for “星 🌍”", model.state.heading)
        assertEquals(LibraryStatus.Loading, model.state.status)
        model.received(load, page())
        assertEquals(LibraryStatus.Ready, model.state.status)
        assertTrue(model.state.items.isEmpty())
        assertFalse(model.state.more)
        assertNull(model.pending)
        model.act(LibraryAction.Browse(LibrarySection.Movies))
        assertEquals("", model.state.draft)
    }

    @Test fun retryKeepsPriorRowsAndDiscardsThePreviousAttempt() {
        model.startFixture()
        model.received(load, page(row("a"), more = true))
        model.act(LibraryAction.More)
        val old = load
        val response = page(row("b"))
        model.failed(old)
        assertEquals(LibraryStatus.Failed, model.state.status)
        assertEquals("a", model.state.items.single().key.providerItemId)
        model.act(LibraryAction.Retry)
        assertNotSame(old, load)
        assertSame(old.query, load.query)
        model.received(old, response)
        assertEquals(LibraryStatus.Loading, model.state.status)
        model.received(load, response)
        assertEquals(listOf("a", "b"), model.state.items.map { it.key.providerItemId })
    }

    @Test fun staleOrOverlappingPageRequiresFreshTraversal() {
        model.startFixture()
        model.received(load, page(row("a"), more = true))
        model.act(LibraryAction.More)
        val obsolete = load
        model.received(load, page(row("a")))
        assertEquals(LibraryStatus.Stale, model.state.status)
        assertTrue(model.state.items.isEmpty())
        model.act(LibraryAction.Retry)
        assertNotSame(obsolete.query, load.query)
        model.received(load, page(row("b"), revision = 4))
        assertEquals("b", model.state.items.single().key.providerItemId)
    }

    @Test fun showFiltersByStableKeyAndKeepsEditionsAndUnnumberedEpisodes() {
        model.startFixture()
        model.act(LibraryAction.Browse(LibrarySection.Shows))
        model.received(load, page(row("alpha", "series"), row("beta", "series")))
        val shows = model.state
        model.act(LibraryAction.Show(shows.items.first().key))
        model.received(load, page(row("other", "episode", "beta", 2), more = true))
        assertTrue(model.state.items.isEmpty())
        assertTrue(model.state.more)
        model.act(LibraryAction.More)
        model.received(load, page(row("ten", "episode", "alpha", 10), row("b", "episode", "alpha", 2),
            row("a", "episode", "alpha", 2), row("special", "episode", "alpha"), row("orphan", "episode")))
        assertEquals(listOf("a", "b", "ten"), model.state.items.map { it.key.providerItemId })
        assertEquals("special", model.state.unnumbered.single().key.providerItemId)
        model.act(LibraryAction.Back)
        assertEquals(shows, model.state)
        model.act(LibraryAction.Show(shows.items.last().key))
        val late = load
        val response = page(row("late", "episode", "beta", 1))
        model.act(LibraryAction.Back)
        model.received(late, response)
        assertEquals(shows, model.state)
    }

    @Test fun laterPagesReorderSeasonsWithoutChangingTheSelectedShowOrLosingEditions() {
        fun episode(id: String, title: String, season: Int, number: Int, show: String = "alpha") =
            row(id, "episode", show, number).put("title", title).apply {
                getJSONObject("metadata").put("SeriesName", "Echo").put("ParentIndexNumber", season)
            }

        model.startFixture()
        model.act(LibraryAction.Browse(LibrarySection.Shows))
        model.received(load, page(row("alpha", "series"), row("beta", "series"), more = true))
        val shows = model.state
        val (alpha, beta) = shows.items.map { it.key }
        model.act(LibraryAction.Show(alpha))
        // Title order puts season ten first and splits the two S01E02 editions.
        fun firstPage() = page(episode("ten", "Arrival", 10, 1), episode("late", "Beacon", 2, 10),
            episode("edition-a", "Echo", 1, 2), more = true)
        model.received(load, firstPage())
        assertEquals(listOf("edition-a", "late", "ten"), model.state.items.map { it.key.providerItemId })
        val firstEdition = model.state.items.first().key
        model.act(LibraryAction.SelectEpisode(firstEdition))
        assertEquals(firstEdition, model.state.selectedEpisode)
        model.act(LibraryAction.More)
        val alphaLoad = load
        fun lastPage() = page(episode("edition-b", "Echo", 1, 2), episode("other", "Echo", 1, 2, "beta"),
            episode("second", "Echo", 2, 1), episode("early", "Opening", 1, 1))
        val tail = lastPage()
        model.received(alphaLoad, tail)
        assertEquals(alpha, model.state.series?.key)
        assertEquals(listOf("early", "edition-a", "edition-b", "second", "late", "ten"),
            model.state.items.map { it.key.providerItemId })
        assertEquals(listOf(1, 2, 10), model.state.items.map { it.seasonNumber }.distinct())
        assertEquals(firstEdition, model.state.items[1].key)
        assertEquals(firstEdition, model.state.selectedEpisode)
        val secondEdition = model.state.items[2].key
        model.act(LibraryAction.SelectEpisode(secondEdition))
        assertEquals(secondEdition, model.state.selectedEpisode)

        model.act(LibraryAction.Back)
        assertEquals(shows, model.state)
        model.act(LibraryAction.Show(beta))
        assertNull(model.state.selectedEpisode)
        model.received(load, firstPage())
        assertTrue(model.state.items.isEmpty())
        assertTrue(model.state.more)
        model.act(LibraryAction.More)
        val betaLoad = load
        model.received(alphaLoad, tail)
        assertSame(betaLoad, model.pending)
        assertEquals(beta, model.state.series?.key)
        assertTrue(model.state.items.isEmpty())
        model.received(betaLoad, lastPage())
        assertEquals("other", model.state.items.single().key.providerItemId)
        model.act(LibraryAction.SelectEpisode(secondEdition))
        assertNull(model.state.selectedEpisode)
        val other = model.state.items.single().key
        model.act(LibraryAction.SelectEpisode(other))
        assertEquals(other, model.state.selectedEpisode)
        model.act(LibraryAction.Back)
        assertEquals(shows, model.state)
        model.act(LibraryAction.More)
        model.received(load, page(row("gamma", "series")))
        assertEquals(listOf("alpha", "beta", "gamma"), model.state.items.map { it.key.providerItemId })
    }

    @Test fun selectionRequiresCurrentMembershipAndCannotSurviveStaleRows() {
        model.startFixture()
        model.act(LibraryAction.Browse(LibrarySection.Shows))
        model.received(load, page(row("alpha", "series")))
        val show = model.state.items.single().key
        model.act(LibraryAction.SelectEpisode(show))
        assertNull(model.state.selectedEpisode)
        model.act(LibraryAction.Show(show))
        model.received(load, page(row("a", "episode", "alpha", 2), row("special", "episode", "alpha"), more = true))
        val special = model.state.unnumbered.single().key
        val numbered = model.state.items.single().key
        model.act(LibraryAction.SelectEpisode(special))
        for (wrong in listOf(show, numbered.copy(provider = "elsewhere"), numbered.copy(principalScope = "other"))) {
            model.act(LibraryAction.SelectEpisode(wrong))
            assertEquals(special, model.state.selectedEpisode)
        }
        model.act(LibraryAction.More)
        model.act(LibraryAction.SelectEpisode(numbered))
        model.failed(load)
        assertEquals(special, model.state.selectedEpisode)
        model.act(LibraryAction.Retry)
        model.failed(load, stale = true)
        assertNull(model.state.selectedEpisode)
        model.act(LibraryAction.SelectEpisode(special))
        assertNull(model.state.selectedEpisode)
    }

    @Test fun scopeChangeDropsParentAndSelection() {
        model.startFixture()
        model.act(LibraryAction.Browse(LibrarySection.Shows))
        model.received(load, page(row("alpha", "series")))
        model.act(LibraryAction.Show(model.state.items.single().key))
        model.received(load, page(row("a", "episode", "alpha", 2), more = true))
        model.act(LibraryAction.SelectEpisode(model.state.items.single().key))
        assertEquals("a", model.state.selectedEpisode?.providerItemId)
        model.act(LibraryAction.More)
        model.received(load, page().copy(principalScope = "other"))
        model.act(LibraryAction.Back)
        assertEquals(MediaLibraryState(), model.state)
        assertNull(model.pending)
    }

    @Test fun newRevisionCannotJoinEpisodesToAnOldSearchResult() {
        model.startFixture()
        model.act(LibraryAction.Edit("Echo"))
        model.act(LibraryAction.Search)
        model.received(load, page(row("alpha", "series")))
        model.act(LibraryAction.Show(model.state.items.single().key))
        model.received(load, page(row("changed", "episode", "alpha", 2), revision = 4))
        assertEquals(LibraryStatus.Stale, model.state.status)
        assertTrue(model.state.items.isEmpty())
        model.act(LibraryAction.Retry)
        assertEquals(LibrarySection.Search, model.state.section)
        assertEquals("Echo", model.state.search)
        assertNull(model.state.series)
        assertEquals(LibraryStatus.Loading, model.state.status)
        model.received(load, page(row("beta", "series"), revision = 4))
        assertEquals("beta", model.state.items.single().key.providerItemId)
    }
}
