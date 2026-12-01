package labs.ozma.android.ui

import android.media.MediaCodec
import android.view.SurfaceHolder
import android.view.SurfaceView
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.calculatePan
import androidx.compose.foundation.gestures.calculateZoom
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.CheckCircle
import androidx.compose.material.icons.filled.Computer
import androidx.compose.material.icons.filled.ContentPaste
import androidx.compose.material.icons.filled.Devices
import androidx.compose.material.icons.filled.Keyboard
import androidx.compose.material.icons.filled.Monitor
import androidx.compose.material.icons.filled.PowerSettingsNew
import androidx.compose.material.icons.filled.QrCodeScanner
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.filled.VolumeOff
import androidx.compose.material.icons.filled.VolumeUp
import androidx.compose.material.icons.filled.ZoomOutMap
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilterChip
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.NavigationBar
import androidx.compose.material3.NavigationBarItem
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import labs.ozma.android.ffi.OzmaNative
import labs.ozma.android.ffi.SessionCallback
import labs.ozma.android.input.HidKeyCodes
import labs.ozma.android.input.KeyMacroEvent
import labs.ozma.android.input.KvmInputController
import labs.ozma.android.input.KvmViewportTransform
import labs.ozma.android.input.PointerMode
import labs.ozma.android.input.StickyModifierBits
import labs.ozma.android.input.TouchAction
import labs.ozma.android.media.KvmMediaPipeline
import labs.ozma.android.media.VideoCodec
import labs.ozma.android.network.ControllerFleetClient
import labs.ozma.android.network.FleetNode
import labs.ozma.android.network.PowerAction
import org.json.JSONArray
import org.json.JSONObject
import kotlin.math.abs

enum class OzmaDestination(val label: String, val icon: ImageVector) {
    FLEET("Fleet", Icons.Default.Computer),
    KVM("KVM Console", Icons.Default.Monitor),
    APPROVALS("Approvals", Icons.Default.CheckCircle),
    ENROLL("Enroll QR", Icons.Default.QrCodeScanner),
    DEVICES("Devices", Icons.Default.Devices),
}

data class PendingApprovalUi(
    val id: String,
    val agentName: String,
    val actionSummary: String,
    val workstation: String,
)

data class EnrolledDeviceUi(
    val id: String,
    val name: String,
    val assignedIp: String,
    val backingTier: String,
    val expiresInDays: Long,
)

private val DefaultSampleNodes = listOf(
    FleetNode("node-1", "lab-workstation-01", "10.200.0.10", "PiKVM / x86_64", true, "primary"),
    FleetNode("node-2", "rack-duo-s", "10.200.0.14", "Milk-V Duo S", true, null),
    FleetNode("node-3", "edge-nanokvm", "10.200.0.21", "NanoKVM", false, null),
)

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun OzmaApp(
    initialEnrollUri: String? = null,
    onEnrollRequested: (String) -> Unit = {},
    fleetClient: ControllerFleetClient? = null,
) {
    var selectedTab by remember {
        mutableStateOf(if (initialEnrollUri != null) OzmaDestination.ENROLL else OzmaDestination.FLEET)
    }
    var selectedNode by remember { mutableStateOf<FleetNode?>(DefaultSampleNodes.first()) }

    MaterialTheme {
        Scaffold(
            topBar = {
                TopAppBar(title = { Text("Ozma Mobile Console — ${selectedTab.label}") })
            },
            bottomBar = {
                NavigationBar {
                    OzmaDestination.entries.forEach { dest ->
                        NavigationBarItem(
                            selected = selectedTab == dest,
                            onClick = { selectedTab = dest },
                            icon = { Icon(dest.icon, contentDescription = dest.label) },
                            label = { Text(dest.label) },
                        )
                    }
                }
            },
        ) { padding ->
            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .padding(padding),
            ) {
                when (selectedTab) {
                    OzmaDestination.FLEET -> FleetScreen(
                        fleetClient = fleetClient,
                        onOpenKvm = { node ->
                            selectedNode = node
                            selectedTab = OzmaDestination.KVM
                        },
                    )
                    OzmaDestination.KVM -> KvmConsoleScreen(
                        node = selectedNode,
                        fleetClient = fleetClient,
                    )
                    OzmaDestination.APPROVALS -> ApprovalsScreen()
                    OzmaDestination.ENROLL -> EnrollQrScreen(
                        initialUri = initialEnrollUri.orEmpty(),
                        onEnrollRequested = onEnrollRequested,
                    )
                    OzmaDestination.DEVICES -> DevicesScreen()
                }
            }
        }
    }
}

@Composable
private fun FleetScreen(
    fleetClient: ControllerFleetClient?,
    onOpenKvm: (FleetNode) -> Unit,
) {
    val scope = rememberCoroutineScope()
    var nodes by remember { mutableStateOf(DefaultSampleNodes) }
    var isLoading by remember { mutableStateOf(false) }
    var statusMessage by remember { mutableStateOf<String?>(null) }

    fun refreshNodes() {
        if (fleetClient == null) {
            statusMessage = "Showing offline preview fleet (controller not enrolled)"
            return
        }
        scope.launch {
            isLoading = true
            val result = withContext(Dispatchers.IO) { fleetClient.listNodes() }
            result.fold(
                onSuccess = { fetched ->
                    nodes = fetched
                    statusMessage = "Loaded ${fetched.size} node(s)"
                },
                onFailure = { err ->
                    statusMessage = "Refresh failed: ${err.message}"
                },
            )
            isLoading = false
        }
    }

    fun dispatchPowerOrRpa(node: FleetNode, label: String, action: () -> Result<Unit>) {
        if (fleetClient == null) {
            statusMessage = "Queued $label for ${node.name} (preview mode)"
            return
        }
        scope.launch {
            val result = withContext(Dispatchers.IO) { action() }
            result.fold(
                onSuccess = { statusMessage = "$label sent to ${node.name}" },
                onFailure = { err -> statusMessage = "$label failed for ${node.name}: ${err.message}" },
            )
        }
    }

    LaunchedEffect(fleetClient) {
        if (fleetClient != null) {
            refreshNodes()
        }
    }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Column(modifier = Modifier.weight(1f)) {
                Text("Managed Fleet (${nodes.size})", style = MaterialTheme.typography.titleMedium)
                if (statusMessage != null) {
                    Text(
                        statusMessage.orEmpty(),
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            }
            OutlinedButton(onClick = { refreshNodes() }, enabled = !isLoading) {
                if (isLoading) {
                    CircularProgressIndicator(modifier = Modifier.size(16.dp), strokeWidth = 2.dp)
                } else {
                    Icon(Icons.Default.Refresh, contentDescription = "Refresh fleet", modifier = Modifier.size(18.dp))
                }
                Spacer(Modifier.width(6.dp))
                Text("Refresh")
            }
        }

        val onlineCount = nodes.count { it.online }
        val totalCount = nodes.size.coerceAtLeast(1)
        val controllerDashboardIr = remember(nodes, fleetClient) {
            val modeLabel = if (fleetClient != null) "Controller Online" else "Preview Mode"
            val pct = (onlineCount * 100) / totalCount
            """
            {
              "viewport": {"x": 0, "y": 0, "width": 1080, "height": 420},
              "nodes": [
                {
                  "id": "ctrl-dashboard",
                  "bounds": {"x": 0, "y": 0, "width": 1080, "height": 420},
                  "role": "panel",
                  "label": "Controller Display IR Dashboard",
                  "children": [
                    {
                      "id": "ctrl-row-header",
                      "bounds": {"x": 0, "y": 0, "width": 1040, "height": 40},
                      "role": "row",
                      "children": [
                        {
                          "id": "ctrl-status-badge",
                          "bounds": {"x": 0, "y": 0, "width": 200, "height": 32},
                          "role": "status",
                          "label": "$modeLabel"
                        },
                        {
                          "id": "ctrl-fleet-summary",
                          "bounds": {"x": 210, "y": 0, "width": 300, "height": 32},
                          "role": "text",
                          "label": "Online Nodes",
                          "value": "$onlineCount / ${nodes.size}"
                        }
                      ]
                    },
                    {
                      "id": "ctrl-fleet-gauge",
                      "bounds": {"x": 0, "y": 48, "width": 1040, "height": 48},
                      "role": "gauge",
                      "label": "Fleet Availability",
                      "value": "$pct%"
                    },
                    {
                      "id": "ctrl-actions-row",
                      "bounds": {"x": 0, "y": 104, "width": 1040, "height": 48},
                      "role": "row",
                      "children": [
                        {
                          "id": "ctrl-action-refresh",
                          "bounds": {"x": 0, "y": 0, "width": 180, "height": 40},
                          "role": "button",
                          "label": "Sync Fleet",
                          "interactive": true,
                          "focused": false
                        },
                        {
                          "id": "ctrl-action-primary-kvm",
                          "bounds": {"x": 190, "y": 0, "width": 200, "height": 40},
                          "role": "button",
                          "label": "Open Primary KVM",
                          "interactive": true,
                          "focused": true
                        }
                      ]
                    }
                  ]
                }
              ]
            }
            """.trimIndent()
        }

        LazyColumn(
            modifier = Modifier.fillMaxSize(),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            item(key = "controller-display-ir-dashboard") {
                DisplayIrRenderer(
                    irJson = controllerDashboardIr,
                    onAction = { actionId ->
                        when (actionId) {
                            "ctrl-action-refresh" -> refreshNodes()
                            "ctrl-action-primary-kvm" -> {
                                val target = nodes.firstOrNull { it.online } ?: nodes.firstOrNull()
                                if (target != null) {
                                    onOpenKvm(target)
                                } else {
                                    statusMessage = "No fleet nodes available"
                                }
                            }
                        }
                    },
                )
            }
            items(nodes, key = { it.id }) { node ->
                FleetNodeCard(
                    node = node,
                    onOpenKvm = { onOpenKvm(node) },
                    onPowerAction = { powerAction ->
                        dispatchPowerOrRpa(node, powerAction.label) {
                            fleetClient!!.powerAction(node.id, powerAction)
                        }
                    },
                    onEnterBios = {
                        dispatchPowerOrRpa(node, "Enter BIOS") {
                            fleetClient!!.rpaEnterBios(node.id)
                        }
                    },
                    onBootUsb = {
                        dispatchPowerOrRpa(node, "Boot USB") {
                            fleetClient!!.rpaSetBootUsb(node.id)
                        }
                    },
                )
            }
        }
    }
}

@Composable
private fun FleetNodeCard(
    node: FleetNode,
    onOpenKvm: () -> Unit,
    onPowerAction: (PowerAction) -> Unit,
    onEnterBios: () -> Unit,
    onBootUsb: () -> Unit,
) {
    var powerMenuExpanded by remember { mutableStateOf(false) }

    Card(modifier = Modifier.fillMaxWidth()) {
        Column(modifier = Modifier.padding(16.dp)) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Box(
                        modifier = Modifier
                            .size(10.dp)
                            .clip(CircleShape)
                            .background(if (node.online) Color(0xFF2E7D32) else Color(0xFFC62828)),
                    )
                    Text(node.name, style = MaterialTheme.typography.titleMedium)
                }
                Surface(
                    shape = RoundedCornerShape(12.dp),
                    color = MaterialTheme.colorScheme.secondaryContainer,
                ) {
                    Text(
                        node.hardwareTarget,
                        style = MaterialTheme.typography.labelSmall,
                        color = MaterialTheme.colorScheme.onSecondaryContainer,
                        modifier = Modifier.padding(horizontal = 8.dp, vertical = 4.dp),
                    )
                }
            }

            Spacer(Modifier.height(4.dp))
            Text(
                buildString {
                    append(node.meshIp)
                    append(" • ")
                    append(if (node.online) "Online" else "Offline")
                    if (!node.activeConsole.isNullOrBlank()) {
                        append(" • Console: ${node.activeConsole}")
                    }
                },
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )

            Spacer(Modifier.height(10.dp))
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Button(onClick = onOpenKvm, enabled = node.online) {
                    Text("Open KVM")
                }

                Box {
                    OutlinedButton(onClick = { powerMenuExpanded = true }) {
                        Icon(
                            Icons.Default.PowerSettingsNew,
                            contentDescription = "Power menu",
                            modifier = Modifier.size(16.dp),
                        )
                        Spacer(Modifier.width(6.dp))
                        Text("Power")
                    }
                    DropdownMenu(
                        expanded = powerMenuExpanded,
                        onDismissRequest = { powerMenuExpanded = false },
                    ) {
                        DropdownMenuItem(
                            text = { Text("Power On") },
                            onClick = {
                                powerMenuExpanded = false
                                onPowerAction(PowerAction.POWER_ON)
                            },
                        )
                        DropdownMenuItem(
                            text = { Text("Power Off") },
                            onClick = {
                                powerMenuExpanded = false
                                onPowerAction(PowerAction.POWER_OFF)
                            },
                        )
                        DropdownMenuItem(
                            text = { Text("Reset") },
                            onClick = {
                                powerMenuExpanded = false
                                onPowerAction(PowerAction.RESET)
                            },
                        )
                        DropdownMenuItem(
                            text = { Text("Enter BIOS") },
                            onClick = {
                                powerMenuExpanded = false
                                onEnterBios()
                            },
                        )
                        DropdownMenuItem(
                            text = { Text("Boot USB") },
                            onClick = {
                                powerMenuExpanded = false
                                onBootUsb()
                            },
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun KvmConsoleScreen(
    node: FleetNode?,
    fleetClient: ControllerFleetClient?,
) {
    val scope = rememberCoroutineScope()
    val clipboardManager = LocalClipboardManager.current
    val inputController = remember { KvmInputController() }
    val mediaPipeline = remember { KvmMediaPipeline() }

    var pointerMode by remember { mutableStateOf(PointerMode.DIRECT_TOUCH) }
    var modifierMask by remember { mutableIntStateOf(0) }
    var connectionStatus by remember { mutableStateOf("Disconnected") }
    var sessionHandle by remember { mutableLongStateOf(0L) }
    var lastMacroStatus by remember { mutableStateOf("Ready") }
    var audioEnabled by remember { mutableStateOf(false) }

    var zoom by remember { mutableFloatStateOf(KvmViewportTransform.MIN_ZOOM) }
    var panX by remember { mutableFloatStateOf(0f) }
    var panY by remember { mutableFloatStateOf(0f) }
    var viewSize by remember { mutableStateOf(IntSize(1, 1)) }

    var showKeyboardDialog by remember { mutableStateOf(false) }
    var keyboardInputText by remember { mutableStateOf("") }
    var showClipboardDialog by remember { mutableStateOf(false) }
    var clipboardInputText by remember { mutableStateOf("") }

    fun sendSerializedEvents(eventsJson: String) {
        if (sessionHandle != 0L) {
            OzmaNative.sendInputEventsSafe(sessionHandle, eventsJson)
        }
    }

    fun sendMacros(label: String, events: List<KeyMacroEvent>) {
        modifierMask = inputController.stickyModifiers
        if (events.isEmpty()) {
            lastMacroStatus = "Ignored ($pointerMode)"
            return
        }
        val arr = JSONArray()
        events.forEach { ev ->
            arr.put(
                JSONObject()
                    .put("type", "key")
                    .put(
                        "data",
                        JSONObject()
                            .put("code", ev.code)
                            .put("down", ev.down)
                            .put("modifiers", ev.modifiers),
                    ),
            )
        }
        sendSerializedEvents(arr.toString())
        lastMacroStatus = "Sent $label (${events.size} events)"
    }

    fun sendTextPayload(kind: String, text: String) {
        if (text.isEmpty() || pointerMode == PointerMode.VIEW_ONLY) return
        val payload = JSONObject()
            .put("type", kind)
            .put("data", JSONObject().put("text", text))
        sendSerializedEvents(JSONArray().put(payload).toString())
        lastMacroStatus = "Sent $kind (${text.length} chars)"
    }

    val sessionCallback = remember(mediaPipeline) {
        object : SessionCallback {
            override fun onVideoAccessUnit(data: ByteArray, ptsUs: Long, isKeyframe: Boolean) {
                val flags = if (isKeyframe) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0
                mediaPipeline.queueVideoAccessUnit(data, ptsUs, flags)
            }

            override fun onAudioPcm(pcm: ByteArray) {
                if (audioEnabled) {
                    mediaPipeline.writeAudioPcm(pcm)
                }
            }

            override fun onStateChanged(stateJson: String) {
                val state = runCatching {
                    JSONObject(stateJson).optString("state", "disconnected")
                }.getOrDefault("disconnected")
                connectionStatus = state.replaceFirstChar { it.uppercase() }
            }
        }
    }

    DisposableEffect(node?.id) {
        onDispose {
            if (sessionHandle != 0L) {
                OzmaNative.disconnectSessionSafe(sessionHandle)
                sessionHandle = 0L
            }
            mediaPipeline.release()
        }
    }

    val sampleSceneJson = remember {
        """
        {
          "viewport": {"x": 0, "y": 0, "width": 1920, "height": 1080},
          "nodes": [
            {
              "id": "card-status",
              "bounds": {"x": 24, "y": 24, "width": 360, "height": 120},
              "z_order": 0,
              "role": "panel",
              "label": "Host Telemetry",
              "value": "CPU 18% • Temp 42°C",
              "interactive": false,
              "focused": false,
              "occluded": false,
              "confidence": 1.0,
              "children": [
                {
                  "id": "btn-bios",
                  "bounds": {"x": 36, "y": 80, "width": 120, "height": 36},
                  "z_order": 1,
                  "role": "button",
                  "label": "UEFI Setup",
                  "interactive": true,
                  "focused": false,
                  "occluded": false,
                  "confidence": 1.0,
                  "children": []
                }
              ]
            }
          ]
        }
        """.trimIndent()
    }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .padding(12.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        // Node header & connection status pill
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Column(modifier = Modifier.weight(1f)) {
                Text(
                    node?.name ?: "No Node Selected",
                    style = MaterialTheme.typography.titleMedium,
                )
                Text(
                    if (node != null) "${node.meshIp} • ${node.hardwareTarget}" else "Select a node from Fleet",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            Surface(
                shape = RoundedCornerShape(16.dp),
                color = when (connectionStatus.lowercase()) {
                    "connected" -> Color(0xFF1B5E20)
                    "connecting" -> Color(0xFFE65100)
                    else -> MaterialTheme.colorScheme.surfaceVariant
                },
            ) {
                Text(
                    connectionStatus,
                    style = MaterialTheme.typography.labelSmall,
                    color = if (connectionStatus.lowercase() in setOf("connected", "connecting")) {
                        Color.White
                    } else {
                        MaterialTheme.colorScheme.onSurfaceVariant
                    },
                    modifier = Modifier.padding(horizontal = 10.dp, vertical = 5.dp),
                )
            }
        }

        // Pointer mode & audio/input toolbar
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .horizontalScroll(rememberScrollState()),
            horizontalArrangement = Arrangement.spacedBy(6.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            PointerMode.entries.forEach { mode ->
                FilterChip(
                    selected = pointerMode == mode,
                    onClick = {
                        pointerMode = mode
                        inputController.pointerMode = mode
                    },
                    label = { Text(mode.name.replace('_', ' ')) },
                )
            }

            IconButton(
                onClick = {
                    audioEnabled = !audioEnabled
                    if (audioEnabled) {
                        runCatching { mediaPipeline.startAudio() }
                        lastMacroStatus = "Audio unmuted"
                    } else {
                        mediaPipeline.stopAudio()
                        lastMacroStatus = "Audio muted"
                    }
                },
            ) {
                Icon(
                    imageVector = if (audioEnabled) Icons.Default.VolumeUp else Icons.Default.VolumeOff,
                    contentDescription = if (audioEnabled) "Mute audio" else "Unmute audio",
                )
            }

            IconButton(onClick = { showKeyboardDialog = true }) {
                Icon(Icons.Default.Keyboard, contentDescription = "Send text")
            }

            IconButton(
                onClick = {
                    clipboardInputText = clipboardManager.getText()?.text.orEmpty()
                    showClipboardDialog = true
                },
            ) {
                Icon(Icons.Default.ContentPaste, contentDescription = "Send clipboard")
            }

            if (zoom > 1.01f) {
                IconButton(
                    onClick = {
                        zoom = KvmViewportTransform.MIN_ZOOM
                        panX = 0f
                        panY = 0f
                    },
                ) {
                    Icon(Icons.Default.ZoomOutMap, contentDescription = "Reset zoom")
                }
            }
        }

        // Pinch-to-zoom + DirectTouch / Trackpad / ViewOnly SurfaceView
        Box(
            modifier = Modifier
                .fillMaxWidth()
                .height(220.dp)
                .clipToBounds()
                .background(Color.Black)
                .border(1.dp, MaterialTheme.colorScheme.outline)
                .onSizeChanged { viewSize = it }
                .pointerInput(pointerMode, viewSize) {
                    awaitEachGesture {
                        val down = awaitFirstDown(requireUnconsumed = false)
                        var lastX = down.position.x
                        var lastY = down.position.y

                        if (pointerMode == PointerMode.DIRECT_TOUCH) {
                            val (nx, ny) = KvmViewportTransform.mapScreenToNormalized(
                                x = lastX,
                                y = lastY,
                                viewW = viewSize.width.toFloat(),
                                viewH = viewSize.height.toFloat(),
                                zoom = zoom,
                                panX = panX,
                                panY = panY,
                            )
                            inputController.translateTouch(TouchAction.DOWN, nx, ny, 1920, 1080)
                                .onSuccess { events -> sendSerializedEvents(JSONArray(events).toString()) }
                        } else if (pointerMode == PointerMode.TRACKPAD) {
                            inputController.translateTouch(TouchAction.DOWN, 0f, 0f, 1920, 1080)
                                .onSuccess { events -> sendSerializedEvents(JSONArray(events).toString()) }
                        }

                        while (true) {
                            val event = awaitPointerEvent()
                            val activePointers = event.changes.filter { it.pressed }
                            if (activePointers.isEmpty()) {
                                if (pointerMode == PointerMode.DIRECT_TOUCH) {
                                    val (nx, ny) = KvmViewportTransform.mapScreenToNormalized(
                                        x = lastX,
                                        y = lastY,
                                        viewW = viewSize.width.toFloat(),
                                        viewH = viewSize.height.toFloat(),
                                        zoom = zoom,
                                        panX = panX,
                                        panY = panY,
                                    )
                                    inputController.translateTouch(TouchAction.UP, nx, ny, 1920, 1080)
                                        .onSuccess { events -> sendSerializedEvents(JSONArray(events).toString()) }
                                } else if (pointerMode == PointerMode.TRACKPAD) {
                                    inputController.translateTouch(TouchAction.UP, 0f, 0f, 1920, 1080)
                                        .onSuccess { events -> sendSerializedEvents(JSONArray(events).toString()) }
                                }
                                break
                            }

                            if (activePointers.size >= 2) {
                                val zoomChange = event.calculateZoom()
                                val panChange = event.calculatePan()
                                if (abs(zoomChange - 1f) > 0.001f || panChange.x != 0f || panChange.y != 0f) {
                                    val newZoom = KvmViewportTransform.clampZoom(zoom * zoomChange)
                                    val (newPanX, newPanY) = KvmViewportTransform.clampPan(
                                        panX = panX + panChange.x,
                                        panY = panY + panChange.y,
                                        viewW = viewSize.width.toFloat(),
                                        viewH = viewSize.height.toFloat(),
                                        zoom = newZoom,
                                    )
                                    zoom = newZoom
                                    panX = newPanX
                                    panY = newPanY
                                    event.changes.forEach { it.consume() }
                                }
                            } else {
                                val change = activePointers.first()
                                val dx = change.position.x - lastX
                                val dy = change.position.y - lastY
                                lastX = change.position.x
                                lastY = change.position.y

                                when (pointerMode) {
                                    PointerMode.DIRECT_TOUCH -> {
                                        val (nx, ny) = KvmViewportTransform.mapScreenToNormalized(
                                            x = lastX,
                                            y = lastY,
                                            viewW = viewSize.width.toFloat(),
                                            viewH = viewSize.height.toFloat(),
                                            zoom = zoom,
                                            panX = panX,
                                            panY = panY,
                                        )
                                        inputController.translateTouch(TouchAction.MOVE, nx, ny, 1920, 1080)
                                            .onSuccess { events -> sendSerializedEvents(JSONArray(events).toString()) }
                                    }
                                    PointerMode.TRACKPAD -> {
                                        if (dx != 0f || dy != 0f) {
                                            inputController.translateTouch(TouchAction.MOVE, dx, dy, 1920, 1080)
                                                .onSuccess { events -> sendSerializedEvents(JSONArray(events).toString()) }
                                        }
                                    }
                                    PointerMode.VIEW_ONLY -> {
                                        if (zoom > 1.01f && (dx != 0f || dy != 0f)) {
                                            val (newPanX, newPanY) = KvmViewportTransform.clampPan(
                                                panX = panX + dx,
                                                panY = panY + dy,
                                                viewW = viewSize.width.toFloat(),
                                                viewH = viewSize.height.toFloat(),
                                                zoom = zoom,
                                            )
                                            panX = newPanX
                                            panY = newPanY
                                        }
                                    }
                                }
                            }
                        }
                    }
                },
            contentAlignment = Alignment.Center,
        ) {
            AndroidView(
                factory = { ctx ->
                    SurfaceView(ctx).apply {
                        holder.addCallback(
                            object : SurfaceHolder.Callback {
                                override fun surfaceCreated(holder: SurfaceHolder) {
                                    runCatching {
                                        mediaPipeline.startVideo(VideoCodec.H264, 1920, 1080, holder.surface)
                                    }
                                    if (node != null) {
                                        connectionStatus = "Connecting"
                                        scope.launch(Dispatchers.IO) {
                                            val cfg = JSONObject()
                                                .put("node_id", node.id)
                                                .put("mesh_ip", node.meshIp)
                                                .toString()
                                            OzmaNative.connectSessionSafe(cfg, sessionCallback).fold(
                                                onSuccess = { handle ->
                                                    sessionHandle = handle
                                                    connectionStatus = "Connected"
                                                },
                                                onFailure = {
                                                    connectionStatus = "Disconnected"
                                                },
                                            )
                                        }
                                    }
                                }

                                override fun surfaceChanged(
                                    holder: SurfaceHolder,
                                    format: Int,
                                    width: Int,
                                    height: Int,
                                ) {}

                                override fun surfaceDestroyed(holder: SurfaceHolder) {
                                    mediaPipeline.stopVideo()
                                    if (sessionHandle != 0L) {
                                        OzmaNative.disconnectSessionSafe(sessionHandle)
                                        sessionHandle = 0L
                                    }
                                }
                            },
                        )
                    }
                },
                modifier = Modifier
                    .fillMaxSize()
                    .graphicsLayer(
                        scaleX = zoom,
                        scaleY = zoom,
                        translationX = panX,
                        translationY = panY,
                    ),
            )
            Text(
                "H.264/H.265 • ${String.format("%.1f", zoom)}x • $lastMacroStatus",
                color = Color.White.copy(alpha = 0.85f),
                style = MaterialTheme.typography.labelSmall,
                modifier = Modifier
                    .align(Alignment.BottomStart)
                    .background(Color.Black.copy(alpha = 0.55f))
                    .padding(horizontal = 6.dp, vertical = 2.dp),
            )
        }

        // Sticky modifiers & core KVM/BIOS macro toolbar
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .horizontalScroll(rememberScrollState()),
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            listOf(
                "Ctrl" to StickyModifierBits.CTRL,
                "Alt" to StickyModifierBits.ALT,
                "Super" to StickyModifierBits.SUPER,
                "Shift" to StickyModifierBits.SHIFT,
            ).forEach { (label, bit) ->
                FilterChip(
                    selected = (modifierMask and bit) != 0,
                    onClick = {
                        inputController.toggleModifier(bit)
                        modifierMask = inputController.stickyModifiers
                    },
                    label = { Text(label) },
                )
            }

            OutlinedButton(onClick = {
                sendMacros("Esc", inputController.buildKeyTap(HidKeyCodes.ESCAPE))
            }) { Text("Esc") }

            OutlinedButton(onClick = {
                sendMacros("Tab", inputController.buildKeyTap(HidKeyCodes.TAB))
            }) { Text("Tab") }

            OutlinedButton(onClick = {
                sendMacros("Del", inputController.buildKeyTap(HidKeyCodes.DELETE))
            }) { Text("Del") }

            OutlinedButton(onClick = {
                sendMacros("Ctrl+Alt+Del", inputController.buildCtrlAltDel())
            }) { Text("Ctrl+Alt+Del") }

            OutlinedButton(onClick = {
                sendMacros("Enter BIOS", inputController.buildEnterBios())
                if (node != null && fleetClient != null) {
                    scope.launch(Dispatchers.IO) {
                        fleetClient.rpaEnterBios(node.id)
                    }
                }
            }) { Text("Enter BIOS") }
        }

        // F1-F12 row
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .horizontalScroll(rememberScrollState()),
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            (1..12).forEach { fn ->
                OutlinedButton(onClick = {
                    sendMacros("F$fn", inputController.buildFunctionKey(fn))
                }) {
                    Text("F$fn")
                }
            }
        }

        Text("Display IR Native Renderer", style = MaterialTheme.typography.titleSmall)
        DisplayIrRenderer(
            irJson = sampleSceneJson,
            onAction = { actionId ->
                when (actionId) {
                    "btn-bios" -> {
                        sendMacros("UEFI Setup", inputController.buildEnterBios())
                        if (node != null && fleetClient != null) {
                            scope.launch(Dispatchers.IO) {
                                fleetClient.rpaEnterBios(node.id)
                            }
                        }
                    }
                    else -> {
                        lastMacroStatus = "Display IR action: $actionId"
                    }
                }
            },
        )
    }

    if (showKeyboardDialog) {
        AlertDialog(
            onDismissRequest = { showKeyboardDialog = false },
            title = { Text("Send Text Input") },
            text = {
                OutlinedTextField(
                    value = keyboardInputText,
                    onValueChange = { keyboardInputText = it },
                    label = { Text("Text to type on remote host") },
                    modifier = Modifier.fillMaxWidth(),
                )
            },
            confirmButton = {
                Button(
                    onClick = {
                        sendTextPayload("text", keyboardInputText)
                        keyboardInputText = ""
                        showKeyboardDialog = false
                    },
                ) {
                    Text("Send")
                }
            },
            dismissButton = {
                TextButton(onClick = { showKeyboardDialog = false }) {
                    Text("Cancel")
                }
            },
        )
    }

    if (showClipboardDialog) {
        AlertDialog(
            onDismissRequest = { showClipboardDialog = false },
            title = { Text("Send Clipboard to Host") },
            text = {
                OutlinedTextField(
                    value = clipboardInputText,
                    onValueChange = { clipboardInputText = it },
                    label = { Text("Clipboard text") },
                    modifier = Modifier.fillMaxWidth(),
                )
            },
            confirmButton = {
                Button(
                    onClick = {
                        sendTextPayload("clipboard", clipboardInputText)
                        showClipboardDialog = false
                    },
                ) {
                    Text("Send Clipboard")
                }
            },
            dismissButton = {
                TextButton(onClick = { showClipboardDialog = false }) {
                    Text("Cancel")
                }
            },
        )
    }
}

@Composable
private fun ApprovalsScreen() {
    var pending by remember {
        mutableStateOf(
            listOf(
                PendingApprovalUi(
                    id = "apr-1",
                    agentName = "ozma-agent",
                    actionSummary = "Run `systemctl restart nginx`",
                    workstation = "lab-workstation-01",
                ),
            ),
        )
    }

    LazyColumn(
        modifier = Modifier
            .fillMaxSize()
            .padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        items(pending, key = { it.id }) { item ->
            Card(modifier = Modifier.fillMaxWidth()) {
                Column(modifier = Modifier.padding(16.dp)) {
                    Text("${item.agentName} @ ${item.workstation}", style = MaterialTheme.typography.titleMedium)
                    Text(item.actionSummary, style = MaterialTheme.typography.bodyMedium)
                    Spacer(Modifier.height(8.dp))
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        Button(onClick = { pending = pending.filterNot { it.id == item.id } }) {
                            Text("Approve")
                        }
                        OutlinedButton(onClick = { pending = pending.filterNot { it.id == item.id } }) {
                            Text("Always Allow")
                        }
                        OutlinedButton(onClick = { pending = pending.filterNot { it.id == item.id } }) {
                            Text("Deny")
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun EnrollQrScreen(
    initialUri: String,
    onEnrollRequested: (String) -> Unit,
) {
    var uriText by remember(initialUri) { mutableStateOf(initialUri) }
    val parseResult = remember(uriText) {
        if (uriText.isBlank()) null else OzmaNative.parseEnrollmentUriSafe(uriText.trim())
    }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Text("Scan Controller QR or Paste Enrollment URI", style = MaterialTheme.typography.titleMedium)
        OutlinedTextField(
            value = uriText,
            onValueChange = { uriText = it },
            label = { Text("ozma-enroll://v1/<token>/<fingerprint>/<endpoint>") },
            modifier = Modifier.fillMaxWidth(),
        )

        parseResult?.fold(
            onSuccess = { parsed ->
                Card(modifier = Modifier.fillMaxWidth()) {
                    Column(modifier = Modifier.padding(12.dp)) {
                        Text("Endpoint: ${parsed.endpoint}")
                        Text("Fingerprint: ${parsed.controllerFingerprint.take(16)}...")
                    }
                }
                Button(onClick = { onEnrollRequested(uriText.trim()) }) {
                    Text("Provision Keys & Enroll")
                }
            },
            onFailure = { err ->
                Text(
                    "Invalid URI: ${err.message}",
                    color = MaterialTheme.colorScheme.error,
                    style = MaterialTheme.typography.bodySmall,
                )
            },
        )
    }
}

@Composable
private fun DevicesScreen() {
    var devices by remember {
        mutableStateOf(
            listOf(
                EnrolledDeviceUi("dev-1", "This Phone (StrongBox)", "10.202.0.2/32", "strongbox", 28),
            ),
        )
    }

    LazyColumn(
        modifier = Modifier
            .fillMaxSize()
            .padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        items(devices, key = { it.id }) { dev ->
            Card(modifier = Modifier.fillMaxWidth()) {
                Column(modifier = Modifier.padding(16.dp)) {
                    Text(dev.name, style = MaterialTheme.typography.titleMedium)
                    Text("${dev.assignedIp} • ${dev.backingTier} • ${dev.expiresInDays}d left")
                    Spacer(Modifier.height(8.dp))
                    OutlinedButton(onClick = { devices = devices.filterNot { it.id == dev.id } }) {
                        Text("Revoke Device")
                    }
                }
            }
        }
    }
}
