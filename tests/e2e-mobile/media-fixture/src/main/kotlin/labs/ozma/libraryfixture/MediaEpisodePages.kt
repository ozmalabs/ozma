package labs.ozma.libraryfixture

/** One serial traversal. Replace the whole instance when the viewer or query changes. */
internal class MediaEpisodePages(first: MediaCatalogQuery) {
    private val rows = linkedMapOf<MediaCatalogKey, MediaCatalogItem>()
    private var snapshot: Pair<String, Long>? = null
    var pending: MediaCatalogQuery? = first
        private set

    val items: List<MediaCatalogItem> get() = rows.values.toList()

    /** Pass the exact request object captured before loading. Ignore late completions. */
    fun accept(request: MediaCatalogQuery, page: MediaCatalogPage): Boolean {
        if (request !== pending) return false
        val identity = page.principalScope to page.snapshotRevision
        require(snapshot == null || snapshot == identity) { "Catalog snapshot changed" }
        // Reject an overlapping page before mutating anything. Equal coordinates can
        // still be distinct editions.
        val keys = page.items.map { it.key }
        require(keys.all { it.principalScope == page.principalScope && it !in rows } &&
            keys.distinct().size == keys.size) { "Invalid catalog item identity" }
        snapshot = identity
        for (item in page.items) rows[item.key] = item
        pending = page.next
        return true
    }

    /** Complete coordinates only. Unnumbered rows remain visible in items. */
    fun numberedEpisodes(series: MediaCatalogKey): List<MediaCatalogItem> =
        rows.values.filter {
            it.mediaType == "episode" && it.key.principalScope == series.principalScope &&
                it.key.provider == series.provider && it.seriesId == series.providerItemId &&
                it.seasonNumber != null && it.episodeNumber != null
        }.sortedWith(compareBy({ it.seasonNumber }, { it.episodeNumber }, { it.key.providerItemId }))
}
