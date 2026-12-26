package labs.ozma.libraryfixture

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.grid.GridCells
import androidx.compose.foundation.lazy.grid.GridItemSpan
import androidx.compose.foundation.lazy.grid.LazyVerticalGrid
import androidx.compose.foundation.lazy.grid.LazyGridScope
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.FilterChip
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.key
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.unit.dp

/** Read-only prototype. The caller owns all state and effects. */
@Composable
fun MediaLibraryScreen(
    state: MediaLibraryState,
    onAction: (LibraryAction) -> Unit,
    modifier: Modifier = Modifier,
) {
    BoxWithConstraints(modifier, contentAlignment = Alignment.TopCenter) {
        val wide = maxWidth >= 600.dp
        val margin = if (wide) 28.dp else 16.dp
        key(state.section, state.search, state.series?.key, state.status == LibraryStatus.MissingViewer) {
            LazyVerticalGrid(
                columns = if (wide) GridCells.Adaptive(260.dp) else GridCells.Fixed(1),
                modifier = Modifier.widthIn(max = 1200.dp).fillMaxWidth(),
                contentPadding = PaddingValues(margin),
                horizontalArrangement = Arrangement.spacedBy(12.dp),
                verticalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                item(span = { GridItemSpan(maxLineSpan) }) {
                    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                        Text("Media library", style = MaterialTheme.typography.headlineLarge,
                            modifier = Modifier.semantics { heading() })
                        if (state.status == LibraryStatus.MissingViewer) {
                            Text("Viewer access required", style = MaterialTheme.typography.titleLarge)
                            Text("This device has no connected library viewer. Device enrollment alone does not grant catalog access.")
                        } else {
                            if (state.series == null) LibraryControls(state, onAction) else {
                                TextButton(onClick = { onAction(LibraryAction.Back) }) { Text("Back to results") }
                            }
                            Text(state.heading, style = MaterialTheme.typography.headlineSmall,
                                modifier = Modifier.semantics { heading() })
                        }
                    }
                }
                if (state.status != LibraryStatus.MissingViewer) {
                    if (state.series != null) {
                        state.items.groupBy { it.seasonNumber }.forEach { (season, items) ->
                            label("Season $season")
                            catalogCards(items, state, onAction)
                        }
                        if (state.unnumbered.isNotEmpty()) {
                            label("Other episodes")
                            catalogCards(state.unnumbered, state, onAction)
                        }
                    } else catalogCards(state.items, state, onAction)
                    item(span = { GridItemSpan(maxLineSpan) }) {
                        LibraryFooter(state, onAction)
                    }
                }
            }
        }
    }
}

@Composable
private fun LibraryControls(state: MediaLibraryState, onAction: (LibraryAction) -> Unit) {
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        OutlinedTextField(
            value = state.draft,
            onValueChange = { onAction(LibraryAction.Edit(it)) },
            label = { Text("Search titles") },
            singleLine = true,
            keyboardOptions = KeyboardOptions(imeAction = ImeAction.Search),
            keyboardActions = KeyboardActions(onSearch = { if (state.canSearch) onAction(LibraryAction.Search) }),
            modifier = Modifier.weight(1f),
        )
        Button(enabled = state.canSearch, onClick = { onAction(LibraryAction.Search) }) { Text("Search") }
    }
    if (state.draft.isNotBlank() && !state.canSearch) Text("Enter up to 200 characters.")
    Row(Modifier.horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(6.dp)) {
        for (section in listOf(LibrarySection.Movies, LibrarySection.Shows, LibrarySection.Episodes)) {
            FilterChip(selected = state.section == section, label = { Text(section.name) },
                onClick = { onAction(LibraryAction.Browse(section)) })
        }
    }
}

private fun LazyGridScope.label(text: String) {
    item(span = { GridItemSpan(maxLineSpan) }) {
        Text(text, style = MaterialTheme.typography.titleLarge, modifier = Modifier.semantics { heading() })
    }
}

private fun LazyGridScope.catalogCards(
    rows: List<MediaCatalogItem>,
    state: MediaLibraryState,
    onAction: (LibraryAction) -> Unit,
) {
    val counts = rows.groupingBy { it.title }.eachCount()
    val seen = mutableMapOf<String, Int>()
    for (row in rows) {
        val number = (seen[row.title] ?: 0) + 1
        seen[row.title] = number
        val count = counts.getValue(row.title)
        // Full provider identity stays in the callback. Display ordinals distinguish equal titles.
        val identity = row.key
        val stableKey = "${identity.principalScope.length}:${identity.principalScope}" +
            "${identity.provider.length}:${identity.provider}${identity.providerItemId}"
        item(key = stableKey) {
            val selected = state.selectedEpisode == identity
            val card = Modifier.fillMaxWidth()
            Card(
                modifier = if (state.series != null && row.mediaType == "episode") {
                    card.selectable(
                        selected = selected,
                        enabled = state.status == LibraryStatus.Ready,
                        role = Role.RadioButton,
                        onClick = { onAction(LibraryAction.SelectEpisode(identity)) },
                    )
                } else card,
                border = if (selected) BorderStroke(2.dp, MaterialTheme.colorScheme.primary) else null,
            ) {
                Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    val facts = listOfNotNull(row.mediaType, row.releaseYear?.toString(),
                        if (count > 1) "Entry $number of $count" else null)
                    Text(facts.joinToString(" · "), style = MaterialTheme.typography.labelLarge,
                        color = MaterialTheme.colorScheme.primary)
                    Text(row.title, style = MaterialTheme.typography.titleMedium)
                    if (row.mediaType == "episode") {
                        val detail = listOfNotNull(row.seriesName, row.seasonNumber?.let { "Season $it" },
                            row.episodeNumber?.let { "Episode $it" })
                        if (detail.isNotEmpty()) Text(detail.joinToString(" · "))
                    }
                    if (row.mediaType == "series") {
                        TextButton(enabled = state.status != LibraryStatus.Loading,
                            onClick = { onAction(LibraryAction.Show(identity)) }) { Text("View episodes") }
                    }
                }
            }
        }
    }
}

@Composable
private fun LibraryFooter(state: MediaLibraryState, onAction: (LibraryAction) -> Unit) {
    Column(Modifier.fillMaxWidth().semantics { liveRegion = LiveRegionMode.Polite },
        verticalArrangement = Arrangement.spacedBy(8.dp), horizontalAlignment = Alignment.CenterHorizontally) {
        when (state.status) {
            LibraryStatus.Loading -> {
                CircularProgressIndicator()
                Text("Loading catalog…")
            }
            LibraryStatus.Failed, LibraryStatus.Stale -> {
                Text(if (state.status == LibraryStatus.Stale) "Catalog changed. Reload from the beginning."
                     else "Could not load this page.")
                Button(onClick = { onAction(LibraryAction.Retry) }) {
                    Text(if (state.status == LibraryStatus.Stale) "Reload" else "Retry")
                }
            }
            LibraryStatus.Ready -> {
                if (state.more) {
                    if (state.series != null) Text("More catalog pages may contain episodes for this show.")
                    Button(onClick = { onAction(LibraryAction.More) }) { Text("Load more") }
                } else if (state.items.isEmpty() && state.unnumbered.isEmpty()) {
                    Text(when {
                        state.series != null -> "No linked episodes in this catalog."
                        state.section == LibrarySection.Search -> "No matching titles."
                        else -> "No titles in this section."
                    })
                }
            }
            LibraryStatus.MissingViewer -> Unit
        }
        Spacer(Modifier.height(8.dp))
    }
}
