package labs.ozma.android.ui

import android.app.ActivityManager
import android.app.Activity
import android.content.Context
import android.graphics.Point
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import labs.ozma.android.crypto.KeystoreIdentityManager
import labs.ozma.android.network.ControllerFleetClient
import org.json.JSONArray
import org.json.JSONObject

class RemoteAppWindowActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val appId = intent.getStringExtra(EXTRA_APP_ID).orEmpty()
        val windowId = intent.getStringExtra(EXTRA_WINDOW_ID).orEmpty()
        val appName = intent.getStringExtra(EXTRA_APP_NAME).orEmpty()
        val title = intent.getStringExtra(EXTRA_WINDOW_TITLE).orEmpty().ifBlank { appName }
        val displayId = intent.getIntExtra(EXTRA_DISPLAY_ID, 0)
        setTaskDescription(ActivityManager.TaskDescription(title))
        setContent {
            MaterialTheme {
                RemoteAppWindowContent(
                    controllerUrl = intent.getStringExtra(EXTRA_CONTROLLER_URL).orEmpty(),
                    controllerPin = intent.getStringExtra(EXTRA_CONTROLLER_PIN).orEmpty(),
                    appId = appId,
                    appName = appName,
                    windowId = windowId,
                    windowTitle = title,
                    displayId = displayId,
                )
            }
        }
    }

    companion object {
        const val EXTRA_APP_ID = "remote_app_id"
        const val EXTRA_APP_NAME = "remote_app_name"
        const val EXTRA_WINDOW_ID = "remote_window_id"
        const val EXTRA_WINDOW_TITLE = "remote_window_title"
        const val EXTRA_CONTROLLER_URL = "controller_url"
        const val EXTRA_CONTROLLER_PIN = "controller_pin"
        const val EXTRA_DISPLAY_ID = "display_id"
    }
}

private fun remoteAppClient(context: Context, baseUrl: String, pin: String): ControllerFleetClient {
    val identity = KeystoreIdentityManager(context.applicationContext)
    return ControllerFleetClient(
        baseUrl = baseUrl,
        pinnedControllerSha256 = pin.takeIf { it.isNotBlank() },
        clientKeyProvider = {
            val key = identity.loadMtlsPrivateKey()
            val cert = identity.loadMtlsCertificate()
            if (key != null && cert != null) key to cert else null
        },
    )
}

@Composable
private fun RemoteAppWindowContent(
    controllerUrl: String,
    controllerPin: String,
    appId: String,
    appName: String,
    windowId: String,
    windowTitle: String,
    displayId: Int,
) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    val client = remember(controllerUrl, controllerPin) {
        remoteAppClient(context, controllerUrl, controllerPin)
    }
    var frame by remember { mutableStateOf<JSONObject?>(null) }
    var status by remember { mutableStateOf("Connecting…") }

    suspend fun refresh() {
        val result = withContext(Dispatchers.IO) {
            client.remoteAppFrame(appId).mapCatching { raw ->
                val requested = JSONObject(raw)
                val placement = JSONObject()
                    .put("window_id", windowId)
                    .put("display_id", "android-display-$displayId")
                    .put("frame_seq", requested.optLong("frame_seq", 1L))
                val updated = client.placeRemoteAppWindow(appId, placement.toString()).getOrThrow()
                JSONObject(updated).optJSONObject("frame") ?: requested
            }
        }
        result.fold(
            onSuccess = { value ->
                frame = value
                status = ""
            },
            onFailure = { error -> status = error.message ?: "Could not load app" },
        )
    }

    fun refreshAfterAction(node: JSONObject) {
        scope.launch(Dispatchers.IO) {
            val payload = JSONObject()
                .put("frame_seq", frame?.optLong("frame_seq", 1L) ?: 1L)
                .put("node_id", node.optString("id"))
                .put("action_id", node.optString("action_id").ifBlank { node.optString("id") })
                .put("params", node.optJSONObject("params") ?: JSONObject())
            val result = client.remoteAppAction(appId, payload.toString())
            withContext(Dispatchers.Main) {
                result.onSuccess { raw ->
                    val next = JSONObject(raw).optJSONObject("next_frame")
                    if (next != null) frame = next
                }.onFailure { status = it.message ?: "Action failed" }
            }
        }
    }

    LaunchedEffect(appId) { refresh() }
    val frameSequence = frame?.optLong("frame_seq", 0L) ?: 0L
    LaunchedEffect(appId, windowId, frameSequence) {
        val activity = context as? Activity ?: return@LaunchedEffect
        if (frameSequence <= 0L) return@LaunchedEffect
        var lastPlacement = ""
        while (isActive) {
            val decor = activity.window.decorView
            val display = activity.windowManager.defaultDisplay
            val screenSize = Point()
            val location = IntArray(2)
            display.getRealSize(screenSize)
            decor.getLocationOnScreen(location)
            val displayIdValue = display.displayId
            val width = decor.width
            val height = decor.height
            if (width > 0 && height > 0 && screenSize.x > 0 && screenSize.y > 0) {
                val layout = JSONArray().put(
                    JSONObject()
                        .put("display_id", "android-display-$displayIdValue")
                        .put(
                            "bounds",
                            JSONObject()
                                .put("x", 0)
                                .put("y", 0)
                                .put("width", screenSize.x)
                                .put("height", screenSize.y),
                        ),
                )
                val placement = JSONObject()
                    .put("window_id", windowId)
                    .put("display_id", "android-display-$displayIdValue")
                    .put("frame_seq", frameSequence)
                    .put("x", location[0])
                    .put("y", location[1])
                    .put("width", width)
                    .put("height", height)
                    .put("display_layout", layout)
                val signature = placement.toString()
                if (signature != lastPlacement) {
                    val result = withContext(Dispatchers.IO) {
                        client.placeRemoteAppWindow(appId, signature)
                    }
                    if (result.isSuccess) lastPlacement = signature
                }
            }
            delay(500)
        }
    }
    val currentFrame = frame
    val graphNodes = currentFrame?.optJSONObject("graph")?.optJSONArray("nodes") ?: JSONArray()
    val window = (0 until graphNodes.length())
        .map { graphNodes.optJSONObject(it) }
        .firstOrNull { node ->
            node != null && node.optString("kind") == "window" && node.optString("window_id") == windowId
        }
    val wanted = remember(window) {
        val ids = window?.optJSONArray("widget_node_ids") ?: JSONArray()
        (0 until ids.length()).map { ids.optString(it) }.toSet()
    }
    val roots = currentFrame?.optJSONArray("nodes") ?: JSONArray()
    val selectedRoots = (0 until roots.length())
        .map { roots.optJSONObject(it) }
        .filter { node -> node != null && (wanted.isEmpty() || wanted.contains(node.optString("id"))) }

    LazyColumn(
        modifier = Modifier.fillMaxSize().padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        item {
            Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                Text(appName, style = MaterialTheme.typography.labelMedium)
                Text(windowTitle, style = MaterialTheme.typography.headlineSmall)
            }
        }
        if (status.isNotBlank()) item { Text(status, color = MaterialTheme.colorScheme.error) }
        items(selectedRoots, key = { it!!.optString("id") }) { root ->
            RemoteAppWidget(
                node = root!!,
                interactive = currentFrame?.optBoolean("interactive", true) ?: false,
                onAction = { node ->
                    refreshAfterAction(node)
                },
            )
        }
        item {
            Button(onClick = { scope.launch(Dispatchers.IO) { refresh() } }, modifier = Modifier.fillMaxWidth()) {
                Text("Refresh")
            }
        }
    }
}

@Composable
private fun RemoteAppWidget(
    node: JSONObject,
    interactive: Boolean,
    onAction: (JSONObject) -> Unit,
) {
    val role = node.optString("role", node.optString("kind", "text")).lowercase()
    val label = node.optString("label", "")
    val value = if (node.has("value") && !node.isNull("value")) node.optString("value") else ""
    val children = node.optJSONArray("children") ?: JSONArray()
    if (role in setOf("button", "action") || node.has("action_id")) {
        Button(
            onClick = { onAction(node) },
            enabled = interactive && node.optBoolean("interactive", true),
            modifier = Modifier.fillMaxWidth(),
        ) { Text(label.ifBlank { value.ifBlank { node.optString("id") } }) }
    } else {
        Card(modifier = Modifier.fillMaxWidth()) {
            Column(
                modifier = Modifier.padding(14.dp),
                verticalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                if (label.isNotBlank()) Text(label, style = MaterialTheme.typography.titleSmall)
                if (value.isNotBlank()) Text(value, style = MaterialTheme.typography.bodyMedium)
                for (index in 0 until children.length()) {
                    children.optJSONObject(index)?.let { child ->
                        RemoteAppWidget(child, interactive, onAction)
                    }
                }
            }
        }
    }
}
