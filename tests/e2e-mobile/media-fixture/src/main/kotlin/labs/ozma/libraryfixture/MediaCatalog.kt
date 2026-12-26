package labs.ozma.libraryfixture

import org.json.JSONException
import org.json.JSONObject

data class MediaCatalogKey(val principalScope: String, val provider: String, val providerItemId: String)

data class MediaCatalogItem(
    val key: MediaCatalogKey,
    val title: String,
    val mediaType: String,
    val releaseYear: Int?,
    val sourceRevision: String,
    val seriesId: String?,
    val seriesName: String?,
    val seasonNumber: Int?,
    val episodeNumber: Int?,
    val seasonId: String? = null,
    val seasonName: String? = null,
    val parentId: String? = null,
)

data class MediaCatalogPage(
    val items: List<MediaCatalogItem>,
    val principalScope: String,
    val snapshotRevision: Long,
    val next: MediaCatalogQuery?,
)

/** Always request fresh rows. Only the previous response can supply a continuation. */
class MediaCatalogQuery private constructor(
    private val term: String?,
    private val mediaType: String?,
    private val limit: Int,
    private val cursor: String? = null,
    private val expectedScope: String? = null,
    private val expectedRevision: Long? = null,
) {
    companion object {
        fun browse(mediaType: String? = null, limit: Int = 50): MediaCatalogQuery {
            require(mediaType == null || mediaType in setOf("movie", "series", "episode"))
            require(limit in 1..100)
            return MediaCatalogQuery(null, mediaType, limit)
        }

        fun search(text: String, limit: Int = 50): MediaCatalogQuery {
            val term = text.trim()
            require(term.codePointCount(0, term.length) in 1..200)
            require(limit in 1..100)
            return MediaCatalogQuery(term, null, limit)
        }
    }

    internal fun parse(body: String): MediaCatalogPage {
        // Do not include the original response or provider metadata in errors.
        val page = try {
            JSONObject(body)
        } catch (_: JSONException) {
            throw IllegalArgumentException("Invalid media catalog response")
        }
        val scope = page.requiredText("principal_scope")
        val revision = page.integer("snapshot_revision")
        require(revision != null && revision >= 0)
        require(expectedScope == null || expectedScope == scope)
        require(expectedRevision == null || expectedRevision == revision)
        val rows = requireNotNull(page.optJSONArray("items"))
        require(rows.length() <= limit)
        val items = List(rows.length()) { index ->
            val row = requireNotNull(rows.optJSONObject(index))
            require(row.requiredText("principal_scope") == scope && row.requiredText("freshness") == "fresh")
            val metadata = row.optJSONObject("metadata")
            val year = row.integer("release_year")
            require(year == null || year in 1800L..3000L)
            val type = row.requiredText("media_type")
            require(mediaType == null || type == mediaType)
            MediaCatalogItem(
                key = MediaCatalogKey(scope, row.requiredText("provider"), row.requiredText("provider_item_id")),
                title = row.requiredText("title"),
                mediaType = type,
                releaseYear = year?.toInt(),
                sourceRevision = row.requiredText("source_revision"),
                seriesId = metadata?.text("SeriesId"),
                seriesName = metadata?.text("SeriesName"),
                seasonNumber = metadata?.numberOrNull("ParentIndexNumber"),
                episodeNumber = metadata?.numberOrNull("IndexNumber"),
                seasonId = metadata?.text("SeasonId"),
                seasonName = metadata?.text("SeasonName"),
                parentId = metadata?.text("ParentId"),
            )
        }
        require(items.map { it.key }.toSet().size == items.size)
        require(page.has("next_cursor"))
        val next = if (page.isNull("next_cursor")) null else {
            val token = page.requiredText("next_cursor")
            require(token.length <= 8192 && token != cursor && items.isNotEmpty())
            MediaCatalogQuery(term, mediaType, limit, token, scope, revision)
        }
        return MediaCatalogPage(items, scope, revision, next)
    }
}

private fun JSONObject.text(key: String) = (opt(key) as? String)?.takeIf { it.isNotBlank() }

private fun JSONObject.requiredText(key: String) = requireNotNull(text(key))

private fun JSONObject.integer(key: String): Long? {
    if (isNull(key)) return null
    val value = opt(key)
    require(value is Int || value is Long)
    return (value as Number).toLong()
}

private fun JSONObject.numberOrNull(key: String) = (opt(key) as? Int)?.takeIf { it >= 0 }
