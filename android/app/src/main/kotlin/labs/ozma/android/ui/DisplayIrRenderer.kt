package labs.ozma.android.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import labs.ozma.android.ffi.DisplayNodeData
import labs.ozma.android.ffi.OzmaNative

/**
 * Semantic role classification for flattened `ozma-display-ir` nodes.
 */
enum class DisplayNodeKind {
    HEADING,
    TEXT,
    CARD,
    PANEL,
    CONTAINER,
    GAUGE,
    PROGRESS,
    STATUS,
    BADGE,
    ROW,
    COLUMN,
    BUTTON,
    UNKNOWN,
}

/**
 * Reconstructed hierarchical node used by [DisplayIrRenderer].
 */
data class DisplayTreeNode(
    val data: DisplayNodeData,
    val kind: DisplayNodeKind,
    val children: List<DisplayTreeNode> = emptyList(),
)

/**
 * Maps a raw Display IR `role` string (case-insensitive) to a [DisplayNodeKind].
 */
fun classifyDisplayRole(role: String): DisplayNodeKind =
    when (role.trim().lowercase()) {
        "heading", "header", "title" -> DisplayNodeKind.HEADING
        "text", "label", "paragraph" -> DisplayNodeKind.TEXT
        "card" -> DisplayNodeKind.CARD
        "panel" -> DisplayNodeKind.PANEL
        "container", "box", "section" -> DisplayNodeKind.CONTAINER
        "gauge", "meter" -> DisplayNodeKind.GAUGE
        "progress", "progressbar" -> DisplayNodeKind.PROGRESS
        "status" -> DisplayNodeKind.STATUS
        "badge", "pill", "chip" -> DisplayNodeKind.BADGE
        "row", "hstack" -> DisplayNodeKind.ROW
        "column", "vstack", "list" -> DisplayNodeKind.COLUMN
        "button", "action", "cta" -> DisplayNodeKind.BUTTON
        else -> DisplayNodeKind.UNKNOWN
    }

/**
 * Reconstructs a forest of [DisplayTreeNode]s from flat [DisplayNodeData] items
 * returned by [OzmaNative.projectDisplayIrSafe].
 */
fun buildDisplayTree(nodes: List<DisplayNodeData>): List<DisplayTreeNode> {
    if (nodes.isEmpty()) return emptyList()

    val childrenByParent = LinkedHashMap<String?, MutableList<DisplayNodeData>>()
    val knownIds = nodes.mapTo(HashSet()) { it.id }

    for (node in nodes) {
        val parentKey = if (node.parentId != null && node.parentId in knownIds) {
            node.parentId
        } else {
            null
        }
        childrenByParent.getOrPut(parentKey) { mutableListOf() }.add(node)
    }

    fun buildNode(data: DisplayNodeData, visited: MutableSet<String>): DisplayTreeNode {
        val childNodes = if (visited.add(data.id)) {
            childrenByParent[data.id].orEmpty().map { buildNode(it, visited) }
        } else {
            emptyList()
        }
        return DisplayTreeNode(
            data = data,
            kind = classifyDisplayRole(data.role),
            children = childNodes,
        )
    }

    val visited = HashSet<String>()
    return childrenByParent[null].orEmpty().map { buildNode(it, visited) }
}

/**
 * Parses a gauge/progress value string (e.g. `"65%"`, `"0.42"`, `"72 / 100"`) into
 * a normalized `0f..1f` fraction, or `null` if indeterminate.
 */
fun parseProgressFraction(value: String?): Float? {
    val raw = value?.trim()?.takeIf { it.isNotEmpty() } ?: return null
    if (raw.endsWith("%")) {
        val pct = raw.removeSuffix("%").trim().toFloatOrNull() ?: return null
        return (pct / 100f).coerceIn(0f, 1f)
    }
    if ('/' in raw) {
        val parts = raw.split('/', limit = 2)
        val num = parts[0].trim().toFloatOrNull()
        val den = parts[1].trim().toFloatOrNull()
        if (num != null && den != null && den > 0f) {
            return (num / den).coerceIn(0f, 1f)
        }
    }
    val numeric = raw.toFloatOrNull() ?: return null
    return if (numeric in 0f..1f) {
        numeric
    } else {
        (numeric / 100f).coerceIn(0f, 1f)
    }
}

/**
 * Rich Jetpack Compose renderer consuming `ozma-display-ir` `PhysicalScene` JSON
 * via [OzmaNative.projectDisplayIrSafe].
 */
@Composable
fun DisplayIrRenderer(
    irJson: String,
    onAction: (actionId: String) -> Unit,
    modifier: Modifier = Modifier,
) {
    val projectionResult = remember(irJson) {
        OzmaNative.projectDisplayIrSafe(irJson)
    }

    projectionResult.fold(
        onSuccess = { projection ->
            val roots = remember(projection) { buildDisplayTree(projection.nodes) }
            Column(
                modifier = modifier.fillMaxWidth(),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                if (roots.isEmpty()) {
                    Text(
                        text = "No Display IR nodes",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                } else {
                    roots.forEach { root ->
                        DisplayIrNodeView(
                            node = root,
                            onAction = onAction,
                        )
                    }
                }
            }
        },
        onFailure = { err ->
            Card(
                modifier = modifier.fillMaxWidth(),
                colors = CardDefaults.cardColors(
                    containerColor = MaterialTheme.colorScheme.errorContainer,
                ),
            ) {
                Text(
                    text = "Display IR error: ${err.message ?: "invalid scene"}",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onErrorContainer,
                    modifier = Modifier.padding(12.dp),
                )
            }
        },
    )
}

@Composable
fun DisplayIrNodeView(
    node: DisplayTreeNode,
    onAction: (actionId: String) -> Unit,
    modifier: Modifier = Modifier,
) {
    val nodeModifier = if (node.data.occluded) {
        modifier.alpha(0.55f)
    } else {
        modifier
    }

    when (node.kind) {
        DisplayNodeKind.HEADING -> {
            Column(modifier = nodeModifier.fillMaxWidth()) {
                val headingText = node.data.label ?: node.data.value ?: node.data.id
                Text(
                    text = headingText,
                    style = MaterialTheme.typography.titleMedium,
                    fontWeight = FontWeight.SemiBold,
                )
                if (!node.data.label.isNullOrBlank() && !node.data.value.isNullOrBlank()) {
                    Text(
                        text = node.data.value,
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            }
        }

        DisplayNodeKind.TEXT -> {
            val text = listOfNotNull(
                node.data.label?.takeIf { it.isNotBlank() },
                node.data.value?.takeIf { it.isNotBlank() },
            ).joinToString(": ").ifEmpty { node.data.id }
            Text(
                text = text,
                style = MaterialTheme.typography.bodyMedium,
                modifier = nodeModifier,
            )
        }

        DisplayNodeKind.CARD,
        DisplayNodeKind.PANEL,
        DisplayNodeKind.CONTAINER,
        -> {
            val border = if (node.data.focused) {
                BorderStroke(1.5.dp, MaterialTheme.colorScheme.primary)
            } else {
                null
            }
            Card(
                modifier = nodeModifier.fillMaxWidth(),
                border = border,
            ) {
                Column(
                    modifier = Modifier.padding(12.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    if (!node.data.label.isNullOrBlank()) {
                        Text(
                            text = node.data.label,
                            style = MaterialTheme.typography.titleSmall,
                            fontWeight = FontWeight.SemiBold,
                        )
                    }
                    if (!node.data.value.isNullOrBlank()) {
                        Text(
                            text = node.data.value,
                            style = MaterialTheme.typography.bodyMedium,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                    node.children.forEach { child ->
                        DisplayIrNodeView(node = child, onAction = onAction)
                    }
                }
            }
        }

        DisplayNodeKind.GAUGE,
        DisplayNodeKind.PROGRESS,
        -> {
            val fraction = remember(node.data.value) { parseProgressFraction(node.data.value) }
            Column(
                modifier = nodeModifier.fillMaxWidth(),
                verticalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(
                        text = node.data.label ?: node.data.id,
                        style = MaterialTheme.typography.labelLarge,
                    )
                    if (!node.data.value.isNullOrBlank()) {
                        Text(
                            text = node.data.value,
                            style = MaterialTheme.typography.labelMedium,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                }
                if (fraction != null) {
                    LinearProgressIndicator(
                        progress = { fraction },
                        modifier = Modifier.fillMaxWidth(),
                    )
                } else {
                    LinearProgressIndicator(modifier = Modifier.fillMaxWidth())
                }
            }
        }

        DisplayNodeKind.STATUS,
        DisplayNodeKind.BADGE,
        -> {
            val badgeText = listOfNotNull(
                node.data.label?.takeIf { it.isNotBlank() },
                node.data.value?.takeIf { it.isNotBlank() },
            ).joinToString(" • ").ifEmpty { node.data.id }
            val normalized = badgeText.lowercase()
            val (bgColor, fgColor) = when {
                normalized.contains("online") ||
                    normalized.contains("healthy") ||
                    normalized.contains("ok") ||
                    normalized.contains("ready") ||
                    normalized.contains("connected") -> Color(0xFF1B5E20) to Color.White
                normalized.contains("warn") ||
                    normalized.contains("degraded") ||
                    normalized.contains("connecting") -> Color(0xFFE65100) to Color.White
                normalized.contains("error") ||
                    normalized.contains("offline") ||
                    normalized.contains("fail") ||
                    normalized.contains("critical") -> Color(0xFFB71C1C) to Color.White
                else -> MaterialTheme.colorScheme.secondaryContainer to MaterialTheme.colorScheme.onSecondaryContainer
            }
            Surface(
                modifier = nodeModifier,
                shape = RoundedCornerShape(12.dp),
                color = bgColor,
            ) {
                Text(
                    text = badgeText,
                    style = MaterialTheme.typography.labelSmall,
                    color = fgColor,
                    modifier = Modifier.padding(horizontal = 10.dp, vertical = 4.dp),
                )
            }
        }

        DisplayNodeKind.ROW -> {
            Row(
                modifier = nodeModifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                node.children.forEach { child ->
                    DisplayIrNodeView(
                        node = child,
                        onAction = onAction,
                    )
                }
            }
        }

        DisplayNodeKind.COLUMN -> {
            Column(
                modifier = nodeModifier.fillMaxWidth(),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                node.children.forEach { child ->
                    DisplayIrNodeView(
                        node = child,
                        onAction = onAction,
                    )
                }
            }
        }

        DisplayNodeKind.BUTTON -> {
            val buttonLabel = node.data.label ?: node.data.value ?: node.data.id
            if (node.data.focused) {
                Button(
                    onClick = { onAction(node.data.id) },
                    enabled = node.data.interactive,
                    modifier = nodeModifier,
                ) {
                    Text(buttonLabel)
                }
            } else {
                OutlinedButton(
                    onClick = { onAction(node.data.id) },
                    enabled = node.data.interactive,
                    modifier = nodeModifier,
                ) {
                    Text(buttonLabel)
                }
            }
        }

        DisplayNodeKind.UNKNOWN -> {
            Card(modifier = nodeModifier.fillMaxWidth()) {
                Column(modifier = Modifier.padding(10.dp)) {
                    Text(
                        text = "${node.data.role.uppercase()} • ${node.data.label ?: node.data.id}",
                        style = MaterialTheme.typography.labelMedium,
                    )
                    if (!node.data.value.isNullOrBlank()) {
                        Spacer(Modifier.height(2.dp))
                        Text(node.data.value, style = MaterialTheme.typography.bodySmall)
                    }
                    node.children.forEach { child ->
                        Spacer(Modifier.height(6.dp))
                        DisplayIrNodeView(node = child, onAction = onAction)
                    }
                }
            }
        }
    }
}
