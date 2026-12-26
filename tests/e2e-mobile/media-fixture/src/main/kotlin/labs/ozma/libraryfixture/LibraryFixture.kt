package labs.ozma.libraryfixture

import org.json.JSONArray
import org.json.JSONObject

/** Local synthetic replies only. Use the same presenter and parser as the screen prototype. */
internal class LibraryFixture {
    private val model = MediaLibraryModel()
    val state: MediaLibraryState get() = model.state
    val actions = mutableListOf<LibraryAction>()

    fun start() {
        model.startFixture()
        reply(emptyList())
    }

    fun dispatch(action: LibraryAction) {
        actions += action
        model.act(action)
        if (state.status != LibraryStatus.Loading) return
        when (state.section) {
            LibrarySection.Movies -> reply(emptyList())
            LibrarySection.Search -> reply(emptyList())
            LibrarySection.Shows -> if (action == LibraryAction.Retry) {
                reply(listOf(series("alpha"), series("beta")))
            } else model.failed(requireNotNull(model.pending))
            LibrarySection.Episodes -> if (action == LibraryAction.More) {
                reply(listOf(episode("edition-b", 2), episode("unrelated", 1, "beta")))
            } else {
                reply(listOf(episode("ten", 10), episode("edition-a", 2)), "page.two")
            }
        }
    }

    private fun row(id: String, title: String, type: String) = JSONObject()
        .put("principal_scope", "fixture").put("provider", "fixture-provider").put("provider_item_id", id)
        .put("title", title).put("media_type", type).put("freshness", "fresh").put("source_revision", "r7")

    private fun series(id: String) = row(id, "Orbit", "series")

    private fun episode(id: String, index: Int, series: String = "alpha") =
        row(id, if (index == 2) "Echo" else if (index == 10) "Finale" else "Other show", "episode")
            .put("metadata", JSONObject().put("SeriesId", series).put("SeriesName", "Orbit")
                .put("ParentIndexNumber", 1).put("IndexNumber", index))

    private fun reply(items: List<JSONObject>, next: String? = null) {
        val request = requireNotNull(model.pending)
        val body = JSONObject().put("principal_scope", "fixture").put("snapshot_revision", 7)
            .put("next_cursor", next ?: JSONObject.NULL).put("items", JSONArray(items))
        model.received(request, request.query.parse(body.toString()))
    }
}
