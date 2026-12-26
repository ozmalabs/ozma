package labs.ozma.libraryfixture


enum class LibrarySection(val filter: String?) { Movies("movie"), Shows("series"), Episodes("episode"), Search(null) }
enum class LibraryStatus { MissingViewer, Loading, Ready, Failed, Stale }

data class MediaLibraryState(
    val status: LibraryStatus = LibraryStatus.MissingViewer,
    val section: LibrarySection = LibrarySection.Movies,
    val draft: String = "",
    val search: String = "",
    val series: MediaCatalogItem? = null,
    val items: List<MediaCatalogItem> = emptyList(),
    val more: Boolean = false,
    val unnumbered: List<MediaCatalogItem> = emptyList(),
    val selectedEpisode: MediaCatalogKey? = null,
) {
    val heading: String get() = series?.title ?: if (section == LibrarySection.Search) "Results for “$search”" else section.name
    val canSearch: Boolean get() = draft.trim().let { it.codePointCount(0, it.length) in 1..200 }
}

sealed interface LibraryAction {
    data class Edit(val value: String) : LibraryAction
    data class Browse(val section: LibrarySection) : LibraryAction
    data class Show(val key: MediaCatalogKey) : LibraryAction
    data class SelectEpisode(val key: MediaCatalogKey) : LibraryAction
    data object Search : LibraryAction
    data object More : LibraryAction
    data object Retry : LibraryAction
    data object Back : LibraryAction
}

/** Each attempt gets a fresh identity, including retries of exactly the same query. */
internal class LibraryLoad(val query: MediaCatalogQuery)

/** Single-threaded prototype presenter. No transport: a harness supplies pages explicitly. */
internal class MediaLibraryModel {
    var state = MediaLibraryState()
        private set
    var pending: LibraryLoad? = null
        private set
    private var traversal: MediaEpisodePages? = null
    private var parent: Pair<MediaLibraryState, MediaEpisodePages>? = null
    private var scope: String? = null
    private var parentRevision: Long? = null

    fun clearViewer() {
        state = MediaLibraryState()
        pending = null
        traversal = null
        parent = null
        scope = null
        parentRevision = null
    }

    fun startFixture() {
        clearViewer()
        start(LibrarySection.Movies)
    }

    private fun start(section: LibrarySection, term: String = "", series: MediaCatalogItem? = null) {
        if (series == null) {
            parent = null
            parentRevision = null
        }
        val query = if (section == LibrarySection.Search) MediaCatalogQuery.search(term)
            else MediaCatalogQuery.browse(section.filter)
        traversal = MediaEpisodePages(query)
        pending = LibraryLoad(query)
        state = MediaLibraryState(LibraryStatus.Loading, section, term, term, series)
    }

    fun act(action: LibraryAction) {
        if (state.status == LibraryStatus.MissingViewer) return
        when (action) {
            is LibraryAction.Edit -> state = state.copy(draft = action.value)
            is LibraryAction.Browse -> if (action.section != LibrarySection.Search) start(action.section)
            LibraryAction.Search -> if (state.canSearch) start(LibrarySection.Search, state.draft.trim())
            LibraryAction.More -> if (state.more && state.status == LibraryStatus.Ready) loadNext()
            LibraryAction.Retry -> when (state.status) {
                LibraryStatus.Stale -> {
                    val saved = parent?.first
                    if (saved != null) start(saved.section, saved.search) else start(state.section, state.search)
                }
                LibraryStatus.Failed -> loadNext()
                else -> Unit
            }
            is LibraryAction.Show -> {
                if (pending != null || state.series != null) return
                val selected = state.items.singleOrNull { it.key == action.key && it.mediaType == "series" } ?: return
                parent = state to requireNotNull(traversal)
                start(LibrarySection.Episodes, series = selected)
            }
            is LibraryAction.SelectEpisode -> {
                if (state.series == null || state.status != LibraryStatus.Ready) return
                // Both lists are already scoped to the current show and snapshot.
                if (state.items.any { it.key == action.key } || state.unnumbered.any { it.key == action.key }) {
                    state = state.copy(selectedEpisode = action.key)
                }
            }
            LibraryAction.Back -> {
                val saved = parent ?: return
                if (state.status == LibraryStatus.Stale) {
                    start(saved.first.section, saved.first.search)
                    return
                }
                state = saved.first
                traversal = saved.second
                pending = null
                parent = null
            }
        }
    }

    private fun loadNext() {
        pending = LibraryLoad(traversal?.pending ?: return)
        state = state.copy(status = LibraryStatus.Loading)
    }

    fun failed(request: LibraryLoad, stale: Boolean = false) {
        if (request !== pending) return
        pending = null
        if (stale) {
            traversal = null
            state = state.copy(status = LibraryStatus.Stale, items = emptyList(), unnumbered = emptyList(),
                more = false, selectedEpisode = null)
        } else state = state.copy(status = LibraryStatus.Failed)
    }

    fun received(request: LibraryLoad, page: MediaCatalogPage) {
        if (request !== pending) return
        if (scope != null && scope != page.principalScope) {
            clearViewer()
            return
        }
        if (state.series != null && parentRevision != page.snapshotRevision) {
            failed(request, stale = true)
            return
        }
        val pages = requireNotNull(traversal)
        try {
            if (!pages.accept(request.query, page)) return
        } catch (_: IllegalArgumentException) {
            failed(request, stale = true)
            return
        }
        scope = page.principalScope
        if (state.series == null) parentRevision = page.snapshotRevision
        pending = null
        val series = state.series?.key
        val items = if (series == null) pages.items else pages.numberedEpisodes(series)
        val unnumbered = if (series == null) emptyList() else pages.items.filter {
            it.mediaType == "episode" && it.key.provider == series.provider &&
                it.key.principalScope == series.principalScope && it.seriesId == series.providerItemId &&
                (it.seasonNumber == null || it.episodeNumber == null)
        }
        state = state.copy(status = LibraryStatus.Ready, items = items, unnumbered = unnumbered,
            more = pages.pending != null)
    }
}
