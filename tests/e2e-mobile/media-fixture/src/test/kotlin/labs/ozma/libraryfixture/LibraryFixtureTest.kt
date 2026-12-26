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
        f.dispatch(LibraryAction.More)
        assertFalse(f.state.more)
        assertEquals(listOf(2, 2, 10), f.state.items.map { it.episodeNumber })
        assertEquals(listOf("edition-a", "edition-b", "ten"), f.state.items.map { it.key.providerItemId })
        f.dispatch(LibraryAction.Back)
        assertEquals(shows, f.state)
        f.dispatch(LibraryAction.Show(shows.items.last().key))
        assertTrue(f.state.items.isEmpty())
        assertTrue(f.state.more)
        f.dispatch(LibraryAction.More)
        assertFalse(f.state.more)
        assertEquals("unrelated", f.state.items.single().key.providerItemId)
    }
}
