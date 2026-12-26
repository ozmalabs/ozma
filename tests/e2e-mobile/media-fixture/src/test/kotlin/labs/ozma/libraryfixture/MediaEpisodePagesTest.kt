package labs.ozma.libraryfixture

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

/** Mirrors tests/unit/controller/test_jellyfin_episode_pages.py at the native catalog boundary. */
class MediaEpisodePagesTest {
    private val scope = "fixture/episodes"
    private val pair = listOf("edition-a", "edition-b")
    private fun key(id: String) = MediaCatalogKey(scope, "jellyfin", id)

    private fun row(id: String, title: String, type: String) = JSONObject()
        .put("provider", "jellyfin").put("provider_item_id", id).put("principal_scope", scope)
        .put("title", title).put("media_type", type).put("source_revision", "initial")
        .put("freshness", "fresh").put("release_year", JSONObject.NULL)

    private fun episode(id: String, title: String, series: String, season: Int, number: Int, tvdb: Int): JSONObject {
        val parent = "$series-s$season"
        return row(id, title, "episode")
            .put("metadata", JSONObject().put("Id", id).put("SeriesId", series).put("SeriesName", "Example")
                .put("SeasonId", parent).put("SeasonName", "Season $season").put("ParentId", parent)
                .put("ParentIndexNumber", season).put("IndexNumber", number))
            .put("media_identity", JSONObject().put("work_id", "episode:tvdb:$tvdb").put("edition_id", "jellyfin:$id"))
    }

    private fun rows(): List<JSONObject> {
        val items = (1..498).filter { it != 2 }.map { i ->
            val suffix = i.toString().padStart(3, '0')
            episode("item-$suffix", (if (i <= 99) "A " else "Z ") + suffix,
                "alpha", 1 + (i - 1) / 50, 1 + (i - 1) % 50, 1000 + i)
        } + episode("other-series", "A 002", "beta", 1, 2, 9999) +
            pair.map { episode(it, "Boundary", "alpha", 1, 2, 1002) }
        return items.sortedWith(compareBy({ it.getString("title") }, { it.getString("provider_item_id") }))
    }

    private fun page(items: List<JSONObject>, cursor: String? = null, revision: Int = 17) = JSONObject()
        .put("principal_scope", scope).put("snapshot_revision", revision)
        .put("next_cursor", cursor ?: JSONObject.NULL).put("items", JSONArray(items)).toString()

    @Test fun nativeCatalogRetainsTypedEpisodeFields() {
        val json = episode("edition-a", "Boundary", "alpha", 1, 2, 1002)
        val parsed = MediaCatalogQuery.browse("episode").parse(page(listOf(json))).items.single()
        assertEquals("alpha", parsed.seriesId)
        assertEquals("Example", parsed.seriesName)
        assertEquals(1, parsed.seasonNumber)
        assertEquals(2, parsed.episodeNumber)
        assertEquals("alpha-s1", parsed.seasonId)
        assertEquals("Season 1", parsed.seasonName)
        assertEquals("alpha-s1", parsed.parentId)
    }

    private fun scan(source: List<JSONObject>, revision: Int = 17): MediaEpisodePages {
        val pages = MediaEpisodePages(MediaCatalogQuery.browse("episode", 100))
        val chunks = source.chunked(100)
        assertEquals(5, chunks.size)
        chunks.forEachIndexed { i, chunk ->
            assertEquals(100, chunk.size)
            val request = requireNotNull(pages.pending)
            val cursor = if (i == chunks.lastIndex) null else "synthetic.$i"
            val result = request.parse(page(chunk, cursor, revision))
            assertTrue(pages.accept(request, result))
            assertFalse(pages.accept(request, result))
        }
        assertNull(pages.pending)
        return pages
    }

    @Test fun fivePagesRetainDistinctEditionsAndSameNameSeries() {
        val source = rows()
        val pages = scan(source)
        val series = MediaCatalogQuery.browse("series").parse(page(listOf(
            row("alpha", "Example", "series"), row("beta", "Example", "series"),
        ))).items
        assertEquals(2, series.size)
        assertEquals(series.first().title, series.last().title)
        val items = pages.items
        assertEquals(500, items.size)
        assertEquals(500, items.map { it.key }.distinct().size)
        assertEquals(source.map { it.getString("provider_item_id") }, items.map { it.key.providerItemId })
        assertEquals(pair, items.slice(99..100).map { it.key.providerItemId })
        val identities = source.slice(99..100).map { it.getJSONObject("media_identity") }
        assertEquals(1, identities.map { it.getString("work_id") }.distinct().size)
        assertEquals(2, identities.map { it.getString("edition_id") }.distinct().size)
        items.zip(source).forEach { (parsed, raw) ->
            val metadata = raw.getJSONObject("metadata")
            assertEquals(raw.getString("title"), parsed.title)
            assertEquals(metadata.getString("SeriesId"), parsed.seriesId)
            assertEquals(metadata.getString("SeriesName"), parsed.seriesName)
            assertEquals(metadata.getString("SeasonId"), parsed.seasonId)
            assertEquals(metadata.getString("SeasonName"), parsed.seasonName)
            assertEquals(metadata.getString("ParentId"), parsed.parentId)
            assertEquals(metadata.getInt("ParentIndexNumber"), parsed.seasonNumber)
            assertEquals(metadata.getInt("IndexNumber"), parsed.episodeNumber)
        }
        val coords = items.groupingBy { Triple(it.seriesId, it.seasonNumber, it.episodeNumber) }.eachCount()
        assertEquals(499, coords.size)
        assertEquals(mapOf(Triple("alpha", 1, 2) to 2), coords.filterValues { it > 1 })
        assertEquals(1, coords[Triple("beta", 1, 2)])
        val alpha = pages.numberedEpisodes(series.first().key)
        assertEquals(499, alpha.size)
        assertEquals(pair, alpha.slice(1..2).map { it.key.providerItemId })
        assertTrue(alpha.indexOfFirst { it.episodeNumber == 2 } < alpha.indexOfFirst { it.episodeNumber == 10 })
        assertTrue(alpha.indexOfFirst { it.seasonNumber == 2 } < alpha.indexOfFirst { it.seasonNumber == 10 })
        assertEquals("other-series", pages.numberedEpisodes(series.last().key).single().key.providerItemId)
        assertTrue(pages.numberedEpisodes(key("alpha").copy(provider = "different")).isEmpty())
        assertTrue(pages.numberedEpisodes(key("alpha").copy(principalScope = "different")).isEmpty())
    }

    @Test fun correctionReplacesOnlyTheAddressedItemOnFreshTraversal() {
        val source = rows()
        val before = scan(source).items
        val corrected = source.toMutableList()
        corrected[100] = episode("edition-b", "Boundary", "alpha", 11, 10, 1002).put("source_revision", "updated")
        val after = scan(corrected, 18)
        assertEquals(before.map { it.key }, after.items.map { it.key })
        assertEquals(listOf(100), before.indices.filter { before[it] != after.items[it] })
        val moved = after.numberedEpisodes(key("alpha")).last()
        assertEquals(key("edition-b"), moved.key)
        assertEquals("alpha-s11", moved.seasonId)
        assertEquals(10, moved.episodeNumber)
    }

    @Test fun missingOrMistypedMetadataNeverCreatesAnEpisodeCoordinate() {
        val request = MediaCatalogQuery.browse("episode")
        val pages = MediaEpisodePages(request)
        val items = listOf(row("none", "Example", "episode")) + listOf(
            "SeriesId" to 42, "ParentIndexNumber" to "2", "IndexNumber" to true,
            "IndexNumber" to -1, "IndexNumber" to JSONObject.NULL,
        ).mapIndexed { i, (field, value) ->
            episode("bad-$i", "Example", "alpha", 1, 2, 1002).apply { getJSONObject("metadata").put(field, value) }
        }
        assertTrue(pages.accept(request, request.parse(page(items))))
        assertEquals(6, pages.items.size)
        assertTrue(pages.numberedEpisodes(key("alpha")).isEmpty())
        assertNull(pages.items.first().seasonId)
    }

    @Test fun overlapAndStaleSnapshotLeaveNoPartialChangesAndNewQueryRejectsLateResults() {
        val first = MediaCatalogQuery.browse("episode")
        val pages = MediaEpisodePages(first)
        val old = episode("edition-a", "Boundary", "alpha", 1, 2, 1002)
        val another = episode("edition-b", "Boundary", "alpha", 1, 2, 1002)
        assertTrue(pages.accept(first, first.parse(page(listOf(old), "next.token"))))
        val next = requireNotNull(pages.pending)
        assertThrows(IllegalArgumentException::class.java) { next.parse(page(listOf(another), revision = 18)) }
        assertThrows(IllegalArgumentException::class.java) {
            pages.accept(next, next.parse(page(listOf(another, old))))
        }
        assertEquals(listOf(key("edition-a")), pages.items.map { it.key })
        val late = next.parse(page(listOf(another)))
        assertThrows(IllegalArgumentException::class.java) { pages.accept(next, late.copy(snapshotRevision = 18)) }
        assertEquals(listOf(key("edition-a")), pages.items.map { it.key })
        val search = MediaCatalogQuery.search("Boundary")
        val reset = MediaEpisodePages(search)
        assertFalse(reset.accept(next, late))
        assertTrue(reset.items.isEmpty())
        assertTrue(reset.accept(search, search.parse(page(listOf(another), revision = 18))))
        assertFalse(reset.accept(next, late))
        assertEquals(listOf(key("edition-b")), reset.items.map { it.key })
    }
}
