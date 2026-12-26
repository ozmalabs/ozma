package labs.ozma.libraryfixture

import org.junit.Assert.*
import org.junit.Test

class LibraryFixtureTest {
    @Test fun fixtureProducesEmptySearchRetryAndBothEditions() {
        val f = LibraryFixture()
        assertEquals(LibraryStatus.MissingViewer, f.state.status)
        f.start()
        assertEquals(LibraryStatus.Ready, f.state.status)
        assertTrue(f.state.items.isEmpty())
        f.dispatch(LibraryAction.Edit("星"))
        f.dispatch(LibraryAction.Search)
        assertEquals("星", f.state.search)
        assertTrue(f.state.items.isEmpty())
        f.dispatch(LibraryAction.Browse(LibrarySection.Shows))
        assertEquals(LibraryStatus.Failed, f.state.status)
        f.dispatch(LibraryAction.Retry)
        val shows = f.state
        assertEquals(listOf("alpha", "beta"), shows.items.map { it.key.providerItemId })
        f.dispatch(LibraryAction.Show(shows.items.first().key))
        assertTrue(f.state.more)
        assertEquals(listOf(2, 10), f.state.items.map { it.episodeNumber })
        val finale = f.state.items.last().key
        f.dispatch(LibraryAction.SelectEpisode(finale))
        assertEquals(finale, f.state.selectedEpisode)
        f.dispatch(LibraryAction.More)
        assertFalse(f.state.more)
        assertEquals(listOf(2, 2, 10), f.state.items.map { it.episodeNumber })
        assertEquals(listOf("edition-a", "edition-b", "ten"), f.state.items.map { it.key.providerItemId })
        assertEquals(finale, f.state.items[2].key)
        assertEquals(finale, f.state.selectedEpisode)
        for (edition in f.state.items.take(2)) {
            f.dispatch(LibraryAction.SelectEpisode(edition.key))
            assertEquals(edition.key, f.state.selectedEpisode)
        }
        f.dispatch(LibraryAction.Back)
        assertEquals(shows, f.state)
        f.dispatch(LibraryAction.Show(shows.items.last().key))
        assertTrue(f.state.items.isEmpty())
        assertTrue(f.state.more)
        f.dispatch(LibraryAction.More)
        assertFalse(f.state.more)
        assertEquals("unrelated", f.state.items.single().key.providerItemId)
        assertNull(f.state.selectedEpisode)
        val other = f.state.items.single().key
        f.dispatch(LibraryAction.SelectEpisode(other))
        assertEquals(other, f.state.selectedEpisode)
        f.dispatch(LibraryAction.Back)
        assertEquals(shows, f.state)
        f.dispatch(LibraryAction.Show(shows.items.first().key))
        assertNull(f.state.selectedEpisode)
        assertTrue(f.state.more)
    }
}
