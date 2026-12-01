package labs.ozma.android.ui

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Card
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import labs.ozma.android.ffi.OzmaNative
import labs.ozma.android.network.ControllerFleetClient
import org.json.JSONArray
import org.json.JSONObject

enum class DoorbellWidgetState(val label: String) {
    IDLE("Idle"),
    RINGING("Ringing"),
    TWO_WAY_ACTIVE("Two-Way Active"),
}

/**
 * Builds an `ozma-display-ir` `PhysicalScene` JSON document representing the
 * Two-Way Video Doorbell Widget UI for [DisplayIrRenderer] / [OzmaNative.projectDisplayIrSafe].
 */
fun buildDoorbellWidgetDisplayIrJson(
    state: DoorbellWidgetState,
    nodeId: String,
    videoUplinkFrames: Long,
    audioUplinkFrames: Long,
    videoDownlinkFrames: Long,
    audioDownlinkFrames: Long,
    doorUnlocked: Boolean,
    talking: Boolean,
): String {
    fun node(
        id: String,
        role: String,
        x: Int,
        y: Int,
        width: Int,
        height: Int,
        label: String? = null,
        value: String? = null,
        interactive: Boolean = false,
        focused: Boolean = false,
        children: List<JSONObject> = emptyList(),
    ): JSONObject = JSONObject().apply {
        put("id", id)
        put(
            "bounds",
            JSONObject()
                .put("x", x)
                .put("y", y)
                .put("width", width)
                .put("height", height),
        )
        put("role", role)
        if (label != null) put("label", label)
        if (value != null) put("value", value)
        if (interactive) put("interactive", true)
        if (focused) put("focused", true)
        if (children.isNotEmpty()) {
            put("children", JSONArray(children))
        }
    }

    val lockText = if (doorUnlocked) "Unlocked" else "Locked"
    val talkText = if (talking) "Talkback: Active" else "Talkback: Standby"

    val rootPanel = node(
        id = "doorbell-widget-panel",
        role = "panel",
        x = 0,
        y = 0,
        width = 1080,
        height = 560,
        label = "Doorbell Widget ($nodeId)",
        value = state.label,
        children = listOf(
            node(
                id = "doorbell-status-row",
                role = "row",
                x = 16,
                y = 16,
                width = 1048,
                height = 40,
                children = listOf(
                    node(
                        id = "doorbell-state-badge",
                        role = "status",
                        x = 16,
                        y = 16,
                        width = 220,
                        height = 32,
                        label = state.label,
                        value = lockText,
                    ),
                    node(
                        id = "doorbell-talk-badge",
                        role = "badge",
                        x = 248,
                        y = 16,
                        width = 240,
                        height = 32,
                        label = talkText,
                    ),
                ),
            ),
            node(
                id = "doorbell-media-row",
                role = "row",
                x = 16,
                y = 64,
                width = 1048,
                height = 36,
                children = listOf(
                    node(
                        id = "doorbell-video-status",
                        role = "text",
                        x = 16,
                        y = 64,
                        width = 500,
                        height = 32,
                        label = "Video",
                        value = "Up $videoUplinkFrames / Down $videoDownlinkFrames",
                    ),
                    node(
                        id = "doorbell-audio-status",
                        role = "text",
                        x = 532,
                        y = 64,
                        width = 500,
                        height = 32,
                        label = "Audio",
                        value = "Up $audioUplinkFrames / Down $audioDownlinkFrames",
                    ),
                ),
            ),
            node(
                id = "doorbell-actions-row-1",
                role = "row",
                x = 16,
                y = 112,
                width = 1048,
                height = 48,
                children = listOf(
                    node(
                        id = "doorbell-ring",
                        role = "button",
                        x = 16,
                        y = 112,
                        width = 240,
                        height = 44,
                        label = "Ring",
                        interactive = state == DoorbellWidgetState.IDLE,
                        focused = state == DoorbellWidgetState.IDLE,
                    ),
                    node(
                        id = "doorbell-answer",
                        role = "button",
                        x = 272,
                        y = 112,
                        width = 240,
                        height = 44,
                        label = "Answer",
                        interactive = state == DoorbellWidgetState.RINGING,
                        focused = state == DoorbellWidgetState.RINGING,
                    ),
                ),
            ),
            node(
                id = "doorbell-actions-row-2",
                role = "row",
                x = 16,
                y = 172,
                width = 1048,
                height = 48,
                children = listOf(
                    node(
                        id = "doorbell-talk",
                        role = "button",
                        x = 16,
                        y = 172,
                        width = 240,
                        height = 44,
                        label = "Push-to-Talk",
                        interactive = state == DoorbellWidgetState.TWO_WAY_ACTIVE,
                        focused = talking,
                    ),
                    node(
                        id = "doorbell-unlock",
                        role = "button",
                        x = 272,
                        y = 172,
                        width = 240,
                        height = 44,
                        label = "Unlock Door",
                        interactive = true,
                        focused = false,
                    ),
                ),
            ),
            node(
                id = "doorbell-actions-row-3",
                role = "row",
                x = 16,
                y = 232,
                width = 1048,
                height = 48,
                children = listOf(
                    node(
                        id = "doorbell-hangup",
                        role = "button",
                        x = 16,
                        y = 232,
                        width = 240,
                        height = 44,
                        label = "Hang Up",
                        interactive = state != DoorbellWidgetState.IDLE,
                        focused = false,
                    ),
                ),
            ),
        ),
    )

    return JSONObject()
        .put(
            "viewport",
            JSONObject()
                .put("x", 0)
                .put("y", 0)
                .put("width", 1080)
                .put("height", 560),
        )
        .put("nodes", JSONArray().put(rootPanel))
        .toString()
}

@Composable
fun DoorbellWidgetCard(
    fleetClient: ControllerFleetClient?,
    activePhoneNodeId: String,
    videoUplinkFrames: Long,
    audioUplinkFrames: Long,
    modifier: Modifier = Modifier,
) {
    val scope = rememberCoroutineScope()
    var doorbellState by remember { mutableStateOf(DoorbellWidgetState.IDLE) }
    var doorUnlocked by remember { mutableStateOf(false) }
    var talking by remember { mutableStateOf(false) }
    var videoDownlinkFrames by remember { mutableLongStateOf(0L) }
    var audioDownlinkFrames by remember { mutableLongStateOf(0L) }
    var liveDisplayIrJson by remember { mutableStateOf<String?>(null) }
    var widgetStatus by remember { mutableStateOf<String?>(null) }

    val fallbackDisplayIrJson = remember(
        doorbellState,
        activePhoneNodeId,
        videoUplinkFrames,
        audioUplinkFrames,
        videoDownlinkFrames,
        audioDownlinkFrames,
        doorUnlocked,
        talking,
    ) {
        buildDoorbellWidgetDisplayIrJson(
            state = doorbellState,
            nodeId = activePhoneNodeId,
            videoUplinkFrames = videoUplinkFrames,
            audioUplinkFrames = audioUplinkFrames,
            videoDownlinkFrames = videoDownlinkFrames,
            audioDownlinkFrames = audioDownlinkFrames,
            doorUnlocked = doorUnlocked,
            talking = talking,
        )
    }

    fun applyLocalTransition(actionId: String) {
        when (actionId) {
            "doorbell-ring" -> {
                doorbellState = DoorbellWidgetState.RINGING
                talking = false
            }
            "doorbell-answer" -> {
                doorbellState = DoorbellWidgetState.TWO_WAY_ACTIVE
            }
            "doorbell-talk" -> {
                if (doorbellState == DoorbellWidgetState.TWO_WAY_ACTIVE) {
                    talking = !talking
                }
            }
            "doorbell-unlock" -> {
                doorUnlocked = !doorUnlocked
            }
            "doorbell-hangup" -> {
                doorbellState = DoorbellWidgetState.IDLE
                talking = false
                doorUnlocked = false
            }
        }
    }

    fun pollDownlinks() {
        val client = fleetClient ?: return
        scope.launch {
            val videoRes = withContext(Dispatchers.IO) {
                client.fetchPhoneVideoDownlinkLatest(activePhoneNodeId)
            }
            val audioRes = withContext(Dispatchers.IO) {
                client.fetchPhoneAudioDownlinkLatest(activePhoneNodeId)
            }
            if (videoRes.isSuccess) {
                videoDownlinkFrames += 1L
            }
            if (audioRes.isSuccess) {
                audioDownlinkFrames += 1L
            }
            widgetStatus = when {
                videoRes.isSuccess || audioRes.isSuccess ->
                    "Downlink synced (V:$videoDownlinkFrames / A:$audioDownlinkFrames)"
                else ->
                    "No downlink frame yet (controller standby)"
            }
        }
    }

    fun handleAction(actionId: String) {
        applyLocalTransition(actionId)
        val client = fleetClient
        if (client == null) {
            liveDisplayIrJson = null
            widgetStatus = "Local preview: $actionId (${doorbellState.label})"
            return
        }

        scope.launch {
            val actionResult = withContext(Dispatchers.IO) {
                client.dispatchDisplayAction(activePhoneNodeId, actionId)
            }
            if (actionResult.isSuccess) {
                val irResult = withContext(Dispatchers.IO) {
                    client.fetchDisplayIr(activePhoneNodeId)
                }
                val fetchedIr = irResult.getOrNull()
                if (!fetchedIr.isNullOrBlank() && OzmaNative.projectDisplayIrSafe(fetchedIr).isSuccess) {
                    liveDisplayIrJson = fetchedIr
                } else {
                    liveDisplayIrJson = null
                }
                if (doorbellState == DoorbellWidgetState.TWO_WAY_ACTIVE) {
                    pollDownlinks()
                } else {
                    widgetStatus = "Dispatched $actionId (${doorbellState.label})"
                }
            } else {
                liveDisplayIrJson = null
                widgetStatus = "Local preview fallback: ${actionResult.exceptionOrNull()?.message ?: actionId}"
            }
        }
    }

    Card(modifier = modifier.fillMaxWidth()) {
        Column(
            modifier = Modifier.padding(16.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Column(modifier = Modifier.weight(1f)) {
                    Text(
                        "Two-Way Video Doorbell Widget",
                        style = MaterialTheme.typography.titleMedium,
                    )
                    Text(
                        "Node: $activePhoneNodeId • ${if (fleetClient != null) "Controller-synced" else "Local preview"}",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
                if (fleetClient != null) {
                    OutlinedButton(onClick = { pollDownlinks() }) {
                        Text("Sync Downlink")
                    }
                }
            }

            Surface(
                shape = RoundedCornerShape(12.dp),
                color = MaterialTheme.colorScheme.surfaceVariant,
            ) {
                Text(
                    "Video Up: $videoUplinkFrames • Video Down: $videoDownlinkFrames | Audio Up: $audioUplinkFrames • Audio Down: $audioDownlinkFrames",
                    style = MaterialTheme.typography.labelSmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp),
                )
            }

            DisplayIrRenderer(
                irJson = liveDisplayIrJson ?: fallbackDisplayIrJson,
                onAction = ::handleAction,
            )

            if (!widgetStatus.isNullOrBlank()) {
                Text(
                    widgetStatus.orEmpty(),
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
        }
    }
}
