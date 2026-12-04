package labs.ozma.android.ui

import android.Manifest
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.net.Uri
import android.content.pm.PackageManager
import android.app.ActivityOptions
import android.hardware.display.DisplayManager
import android.hardware.usb.UsbManager
import android.media.MediaCodec
import android.os.Build
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.Display
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.camera.core.CameraSelector
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.Preview
import androidx.camera.lifecycle.ProcessCameraProvider
import androidx.camera.view.PreviewView
import androidx.compose.material3.CardDefaults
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
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.CheckCircle
import androidx.compose.material.icons.filled.Computer
import androidx.compose.material.icons.filled.ContentPaste
import androidx.compose.material.icons.filled.Devices
import androidx.compose.material.icons.filled.Keyboard
import androidx.compose.material.icons.filled.Mic
import androidx.compose.material.icons.filled.MicOff
import androidx.compose.material.icons.filled.Monitor
import androidx.compose.material.icons.filled.Pause
import androidx.compose.material.icons.filled.PlayArrow
import androidx.compose.material.icons.filled.PowerSettingsNew
import androidx.compose.material.icons.filled.QrCodeScanner
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.filled.Security
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material.icons.filled.Usb
import androidx.compose.material.icons.filled.VerifiedUser
import androidx.compose.material.icons.filled.Videocam
import androidx.compose.material.icons.filled.VideocamOff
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
import androidx.compose.material3.NavigationRail
import androidx.compose.material3.NavigationRailItem
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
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
import androidx.compose.runtime.rememberUpdatedState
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
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.content.ContextCompat
import androidx.lifecycle.compose.LocalLifecycleOwner
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import labs.ozma.android.crypto.KeystoreIdentityManager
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
import labs.ozma.android.network.ApprovalDecision
import labs.ozma.android.network.ControllerFleetClient
import labs.ozma.android.network.FleetNode
import labs.ozma.android.network.MobileDeviceInfo
import labs.ozma.android.network.MobileEnrollmentClient
import labs.ozma.android.network.PendingApproval
import labs.ozma.android.network.PowerAction
import labs.ozma.android.network.RemoteOzmaApp
import labs.ozma.android.node.PhoneAudioCapture
import labs.ozma.android.node.PhoneAudioUplinkQueue
import labs.ozma.android.node.PhoneCameraAnalyzer
import labs.ozma.android.node.PhoneNodeService
import labs.ozma.android.node.PhoneVideoUplinkQueue
import labs.ozma.android.node.buildPhoneNodeRegistrationPayload
import labs.ozma.android.onboarding.NodeOnboardingFormat
import labs.ozma.android.onboarding.OnboardingPayload
import labs.ozma.android.onboarding.QrAndNfcOnboarding
import labs.ozma.android.onboarding.QrImageAnalyzer
import labs.ozma.android.usb.EnumeratedUsbDevice
import labs.ozma.android.usb.UsbOtgProvisioner
import labs.ozma.android.usb.UsbSerialLineBuffer
import labs.ozma.android.usb.UsbSerialSession
import labs.ozma.android.usb.UsbTargetKind
import labs.ozma.android.usb.buildUsbProvisioningCommand
import labs.ozma.android.workers.CertLifecycleState
import labs.ozma.android.workers.RenewalSchedule
import org.json.JSONArray
import org.json.JSONObject
import java.util.Locale
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicLong
import kotlin.math.abs

enum class OzmaDestination(val label: String, val icon: ImageVector) {
    FLEET("Fleet", Icons.Default.Computer),
    KVM("KVM Console", Icons.Default.Monitor),
    APPS("Remote Apps", Icons.Default.Computer),
    APPROVALS("Approvals", Icons.Default.CheckCircle),
    ENROLL("Enroll QR", Icons.Default.QrCodeScanner),
    DEVICES("Devices", Icons.Default.Devices),
    SETTINGS("Settings", Icons.Default.Settings),
}

private val DefaultSampleNodes = listOf(
    FleetNode("node-1", "lab-workstation-01", "10.200.0.10", "PiKVM / x86_64", true, "primary"),
    FleetNode("node-2", "rack-duo-s", "10.200.0.14", "Milk-V Duo S", true, null),
    FleetNode("node-3", "edge-nanokvm", "10.200.0.21", "NanoKVM", false, null),
)

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun OzmaApp(
    initialEnrollUri: String? = null,
    initialTab: OzmaDestination? = null,
    onEnrollRequested: (String) -> Unit = {},
    fleetClient: ControllerFleetClient? = null,
    mobileClient: MobileEnrollmentClient? = null,
    enrollmentStatus: String? = null,
    isEnrolling: Boolean = false,
    tunnelStateLabel: String = "DOWN",
    onStartTunnel: () -> Unit = {},
    onStopTunnel: () -> Unit = {},
    controllerUrl: String = "",
    controllerPin: String = "",
    onSaveControllerConfig: (String, String) -> Unit = { _, _ -> },
    certVersion: Int = 0,
    settingsStatus: String? = null,
    isRenewingCert: Boolean = false,
    onRenewCertificate: () -> Unit = {},
    onResetIdentity: () -> Unit = {},
    requireDeviceAuth: Boolean = false,
    onToggleRequireDeviceAuth: (Boolean) -> Unit = {},
) {
    val isWideWindow = LocalConfiguration.current.screenWidthDp >= 840
    var selectedTab by remember {
        mutableStateOf(
            initialTab ?: if (initialEnrollUri != null) OzmaDestination.ENROLL else OzmaDestination.FLEET,
        )
    }
    var selectedNode by remember { mutableStateOf<FleetNode?>(DefaultSampleNodes.first()) }

    LaunchedEffect(initialEnrollUri) {
        if (!initialEnrollUri.isNullOrBlank()) {
            selectedTab = OzmaDestination.ENROLL
        }
    }
    LaunchedEffect(initialTab) {
        if (initialTab != null) {
            selectedTab = initialTab
        }
    }

    MaterialTheme {
        Scaffold(
            topBar = {
                TopAppBar(title = { Text("Ozma Mobile Console — ${selectedTab.label}") })
            },
            bottomBar = {
                if (!isWideWindow) {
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
                }
            },
        ) { padding ->
            Row(
                modifier = Modifier.fillMaxSize().padding(padding),
            ) {
                if (isWideWindow) {
                    NavigationRail {
                        OzmaDestination.entries.forEach { dest ->
                            NavigationRailItem(
                                selected = selectedTab == dest,
                                onClick = { selectedTab = dest },
                                icon = { Icon(dest.icon, contentDescription = dest.label) },
                                label = { Text(dest.label) },
                                alwaysShowLabel = true,
                            )
                        }
                    }
                }
                Box(modifier = Modifier.weight(1f).fillMaxSize()) {
                    when (selectedTab) {
                    OzmaDestination.FLEET -> FleetScreen(
                        fleetClient = fleetClient,
                        onOpenKvm = { node ->
                            selectedNode = node
                            selectedTab = OzmaDestination.KVM
                        },
                        onOpenEnroll = { selectedTab = OzmaDestination.ENROLL },
                        onOpenSettings = { selectedTab = OzmaDestination.SETTINGS },
                    )
                    OzmaDestination.KVM -> KvmConsoleScreen(
                        node = selectedNode,
                        fleetClient = fleetClient,
                    )
                    OzmaDestination.APPS -> RemoteAppsScreen(
                        fleetClient = fleetClient,
                        controllerUrl = controllerUrl,
                        controllerPin = controllerPin,
                    )
                    OzmaDestination.APPROVALS -> ApprovalsScreen(fleetClient = fleetClient)
                    OzmaDestination.ENROLL -> EnrollQrScreen(
                        initialUri = initialEnrollUri.orEmpty(),
                        enrollmentStatus = enrollmentStatus,
                        isEnrolling = isEnrolling,
                        onEnrollRequested = onEnrollRequested,
                        fleetClient = fleetClient,
                    )
                    OzmaDestination.DEVICES -> DevicesScreen(
                        mobileClient = mobileClient,
                        fleetClient = fleetClient,
                        controllerUrl = controllerUrl,
                    )
                    OzmaDestination.SETTINGS -> SettingsScreen(
                        tunnelStateLabel = tunnelStateLabel,
                        onStartTunnel = onStartTunnel,
                        onStopTunnel = onStopTunnel,
                        controllerUrl = controllerUrl,
                        controllerPin = controllerPin,
                        onSaveControllerConfig = onSaveControllerConfig,
                        certVersion = certVersion,
                        settingsStatus = settingsStatus,
                        isRenewingCert = isRenewingCert,
                        onRenewCertificate = onRenewCertificate,
                        onResetIdentity = onResetIdentity,
                        requireDeviceAuth = requireDeviceAuth,
                        onToggleRequireDeviceAuth = onToggleRequireDeviceAuth,
                    )
                    }
                }
            }
        }
    }
}

@Composable
private fun RemoteAppsScreen(
    fleetClient: ControllerFleetClient?,
    controllerUrl: String,
    controllerPin: String,
) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var apps by remember { mutableStateOf<List<RemoteOzmaApp>>(emptyList()) }
    var selectedApp by remember { mutableStateOf<RemoteOzmaApp?>(null) }
    var frame by remember { mutableStateOf<JSONObject?>(null) }
    var status by remember { mutableStateOf("Loading remote apps…") }
    val displays = remember {
        (context.getSystemService(Context.DISPLAY_SERVICE) as DisplayManager).displays.toList()
    }
    var selectedDisplayId by remember { mutableIntStateOf(Display.DEFAULT_DISPLAY) }

    fun refreshApps() {
        val client = fleetClient
        if (client == null) {
            status = "Enroll this device with a controller to browse remote apps."
            return
        }
        scope.launch(Dispatchers.IO) {
            client.listRemoteApps().fold(
                onSuccess = { result ->
                    withContext(Dispatchers.Main) {
                        apps = result
                        status = if (result.isEmpty()) "No apps are available." else ""
                    }
                },
                onFailure = { error -> withContext(Dispatchers.Main) { status = error.message ?: "Could not load apps" } },
            )
        }
    }

    LaunchedEffect(fleetClient) { refreshApps() }

    fun requestApp(app: RemoteOzmaApp) {
        selectedApp = app
        frame = null
        status = "Requesting ${app.name} and all of its windows…"
        val client = fleetClient ?: return
        scope.launch(Dispatchers.IO) {
            client.remoteAppFrame(app.appId).fold(
                onSuccess = { raw ->
                    withContext(Dispatchers.Main) {
                        frame = JSONObject(raw)
                        status = ""
                    }
                },
                onFailure = { error -> withContext(Dispatchers.Main) { status = error.message ?: "Could not open app" } },
            )
        }
    }

    fun openWindow(app: RemoteOzmaApp, window: JSONObject, displayId: Int = selectedDisplayId) {
        val windowId = window.optString("window_id", "main")
        val title = window.optString("title", window.optString("name", app.name))
        val intent = Intent(context, RemoteAppWindowActivity::class.java).apply {
            putExtra(RemoteAppWindowActivity.EXTRA_APP_ID, app.appId)
            putExtra(RemoteAppWindowActivity.EXTRA_APP_NAME, app.name)
            putExtra(RemoteAppWindowActivity.EXTRA_WINDOW_ID, windowId)
            putExtra(RemoteAppWindowActivity.EXTRA_WINDOW_TITLE, title)
            putExtra(RemoteAppWindowActivity.EXTRA_CONTROLLER_URL, controllerUrl)
            putExtra(RemoteAppWindowActivity.EXTRA_CONTROLLER_PIN, controllerPin)
            putExtra(RemoteAppWindowActivity.EXTRA_DISPLAY_ID, displayId)
            data = Uri.parse("ozma://remote-app/${Uri.encode(app.appId)}/${Uri.encode(windowId)}")
            flags = Intent.FLAG_ACTIVITY_NEW_DOCUMENT or Intent.FLAG_ACTIVITY_MULTIPLE_TASK
        }
        val options = ActivityOptions.makeBasic().setLaunchDisplayId(displayId)
        runCatching { context.startActivity(intent, options.toBundle()) }
            .onFailure { context.startActivity(intent) }
    }

    val graphNodes = frame?.optJSONObject("graph")?.optJSONArray("nodes") ?: JSONArray()
    val windows = (0 until graphNodes.length())
        .mapNotNull { graphNodes.optJSONObject(it) }
        .filter { it.optString("kind") == "window" }

    LazyColumn(
        modifier = Modifier.fillMaxSize().padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        item {
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
                Text("Remote apps", style = MaterialTheme.typography.headlineSmall, modifier = Modifier.weight(1f))
                OutlinedButton(onClick = { refreshApps() }) { Text("Refresh") }
            }
        }
        if (status.isNotBlank()) item { Text(status, color = MaterialTheme.colorScheme.onSurfaceVariant) }
        items(apps, key = { it.appId }) { app ->
            Card(modifier = Modifier.fillMaxWidth()) {
                Column(
                    modifier = Modifier.padding(14.dp),
                    verticalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    Text(app.name, style = MaterialTheme.typography.titleMedium)
                    Text("${app.category} · ${app.appId}", style = MaterialTheme.typography.labelSmall)
                    if (app.description.isNotBlank()) Text(app.description)
                    Button(onClick = { requestApp(app) }) { Text("Request app windows") }
                }
            }
        }
        if (selectedApp != null && windows.isNotEmpty()) {
            item {
                Text("${selectedApp!!.name}: ${windows.size} window(s)", style = MaterialTheme.typography.titleMedium)
                Text("Show windows on", style = MaterialTheme.typography.labelMedium)
                Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    displays.forEach { display ->
                        FilterChip(
                            selected = selectedDisplayId == display.displayId,
                            onClick = { selectedDisplayId = display.displayId },
                            label = { Text(display.name.ifBlank { "Display ${display.displayId}" }) },
                        )
                    }
                }
                Button(onClick = { windows.forEach { openWindow(selectedApp!!, it, selectedDisplayId) } }) {
                    Text("Open all as app windows")
                }
            }
            items(windows, key = { it.optString("window_id") }) { window ->
                OutlinedButton(
                    onClick = { openWindow(selectedApp!!, window) },
                    modifier = Modifier.fillMaxWidth(),
                ) {
                    Text(window.optString("title", window.optString("window_id")))
                }
            }
        }
    }
}

@Composable
private fun FleetScreen(
    fleetClient: ControllerFleetClient?,
    onOpenKvm: (FleetNode) -> Unit,
    onOpenEnroll: () -> Unit = {},
    onOpenSettings: () -> Unit = {},
) {
    val scope = rememberCoroutineScope()
    var nodes by remember { mutableStateOf(DefaultSampleNodes) }
    var liveDisplayIr by remember { mutableStateOf<String?>(null) }
    var isLoading by remember { mutableStateOf(false) }
    var statusMessage by remember { mutableStateOf<String?>(null) }

    fun refreshNodes() {
        if (fleetClient == null) {
            liveDisplayIr = null
            statusMessage = "Showing offline preview fleet (controller not enrolled)"
            return
        }
        scope.launch {
            isLoading = true
            val (result, irResult) = withContext(Dispatchers.IO) {
                fleetClient.listNodes() to fleetClient.fetchDisplayIr()
            }
            irResult.getOrNull()?.takeIf { it.isNotBlank() }?.let { fetchedIr ->
                liveDisplayIr = fetchedIr
            }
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

    fun dispatchDisplayIrAction(actionId: String) {
        if (fleetClient == null) {
            statusMessage = "Queued Display IR action $actionId (preview mode)"
            return
        }
        scope.launch {
            val result = withContext(Dispatchers.IO) {
                fleetClient.dispatchDisplayAction(nodeId = null, actionId = actionId)
            }
            result.fold(
                onSuccess = { statusMessage = "Display IR action $actionId sent" },
                onFailure = { err -> statusMessage = "Display IR action $actionId failed: ${err.message}" },
            )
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

        if (fleetClient == null) {
            Card(
                modifier = Modifier.fillMaxWidth(),
                colors = CardDefaults.cardColors(
                    containerColor = MaterialTheme.colorScheme.secondaryContainer,
                ),
            ) {
                Column(
                    modifier = Modifier.padding(16.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Text(
                        "Enroll this device",
                        style = MaterialTheme.typography.titleMedium,
                        color = MaterialTheme.colorScheme.onSecondaryContainer,
                    )
                    Text(
                        "This device is not yet enrolled with an Ozma controller. Scan an enrollment QR code or configure your controller URL in Settings to manage your live fleet.",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSecondaryContainer,
                    )
                    Row(
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Button(onClick = onOpenEnroll) {
                            Icon(
                                Icons.Default.QrCodeScanner,
                                contentDescription = null,
                                modifier = Modifier.size(18.dp),
                            )
                            Spacer(Modifier.width(6.dp))
                            Text("Enroll QR")
                        }
                        OutlinedButton(onClick = onOpenSettings) {
                            Icon(
                                Icons.Default.Settings,
                                contentDescription = null,
                                modifier = Modifier.size(18.dp),
                            )
                            Spacer(Modifier.width(6.dp))
                            Text("Settings")
                        }
                    }
                }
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
                    irJson = liveDisplayIr ?: controllerDashboardIr,
                    onAction = { actionId ->
                        when (actionId) {
                            "ctrl-action-refresh", "btn-refresh" -> {
                                refreshNodes()
                                if (fleetClient != null) {
                                    dispatchDisplayIrAction(actionId)
                                }
                            }
                            "ctrl-action-primary-kvm", "btn-kvm" -> {
                                val target = nodes.firstOrNull { it.online } ?: nodes.firstOrNull()
                                if (target != null) {
                                    onOpenKvm(target)
                                } else {
                                    statusMessage = "No fleet nodes available"
                                }
                                if (fleetClient != null) {
                                    dispatchDisplayIrAction(actionId)
                                }
                            }
                            else -> dispatchDisplayIrAction(actionId)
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
    var videoCodec by remember { mutableStateOf(VideoCodec.H264) }
    var activeSurface by remember { mutableStateOf<android.view.Surface?>(null) }

    var zoom by remember { mutableFloatStateOf(KvmViewportTransform.MIN_ZOOM) }
    var panX by remember { mutableFloatStateOf(0f) }
    var panY by remember { mutableFloatStateOf(0f) }
    var viewSize by remember { mutableStateOf(IntSize(1, 1)) }

    var showKeyboardDialog by remember { mutableStateOf(false) }
    var keyboardInputText by remember { mutableStateOf("") }
    var showClipboardDialog by remember { mutableStateOf(false) }
    var clipboardInputText by remember { mutableStateOf("") }
    var isSyncingClipboard by remember { mutableStateOf(false) }
    var clipboardSyncStatus by remember { mutableStateOf<String?>(null) }
    var liveDisplayIr by remember(node?.id) { mutableStateOf<String?>(null) }

    fun refreshNodeDisplayIr() {
        val targetNode = node
        if (fleetClient == null || targetNode == null) {
            liveDisplayIr = null
            return
        }
        scope.launch {
            val irResult = withContext(Dispatchers.IO) {
                fleetClient.fetchDisplayIr(targetNode.id)
            }
            irResult.getOrNull()?.takeIf { it.isNotBlank() }?.let { fetchedIr ->
                liveDisplayIr = fetchedIr
            }
        }
    }

    fun dispatchKvmDisplayAction(actionId: String) {
        if (fleetClient == null) {
            lastMacroStatus = "Display IR action: $actionId (preview)"
            return
        }
        scope.launch {
            val result = withContext(Dispatchers.IO) {
                fleetClient.dispatchDisplayAction(node?.id, actionId)
            }
            result.fold(
                onSuccess = { lastMacroStatus = "Display IR action sent: $actionId" },
                onFailure = { err -> lastMacroStatus = "Display IR action failed: ${err.message}" },
            )
        }
    }

    LaunchedEffect(node?.id, fleetClient) {
        refreshNodeDisplayIr()
    }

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
        }
    }

    DisposableEffect(Unit) {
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

        // Compact telemetry/status strip
        Surface(
            modifier = Modifier.fillMaxWidth(),
            shape = RoundedCornerShape(8.dp),
            color = MaterialTheme.colorScheme.surfaceVariant,
        ) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 10.dp, vertical = 6.dp),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    "Codec: ${videoCodec.name}",
                    style = MaterialTheme.typography.labelSmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                Text(
                    "Zoom: ${String.format(Locale.US, "%.1f", zoom)}x",
                    style = MaterialTheme.typography.labelSmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                Text(
                    "Audio: ${if (audioEnabled) "Live" else "Muted"}",
                    style = MaterialTheme.typography.labelSmall,
                    color = if (audioEnabled) {
                        MaterialTheme.colorScheme.primary
                    } else {
                        MaterialTheme.colorScheme.onSurfaceVariant
                    },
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

            VideoCodec.entries.forEach { codec ->
                FilterChip(
                    selected = videoCodec == codec,
                    onClick = {
                        videoCodec = codec
                        activeSurface?.let { surface ->
                            runCatching {
                                mediaPipeline.reconfigureVideo(codec, 1920, 1080, surface)
                                lastMacroStatus = "Decoder switched to ${codec.name}"
                            }
                        }
                    },
                    label = { Text(codec.name) },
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
                    clipboardSyncStatus = null
                    showClipboardDialog = true
                },
            ) {
                Icon(Icons.Default.ContentPaste, contentDescription = "Clipboard sync")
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
                                    activeSurface = holder.surface
                                    runCatching {
                                        mediaPipeline.startVideo(videoCodec, 1920, 1080, holder.surface)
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
                                                    refreshNodeDisplayIr()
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
                                    activeSurface = null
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
                "${videoCodec.name} • ${String.format(Locale.US, "%.1f", zoom)}x • ${if (audioEnabled) "Live" else "Muted"} • $lastMacroStatus",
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
            irJson = liveDisplayIr ?: sampleSceneJson,
            onAction = { actionId ->
                when (actionId) {
                    "btn-bios" -> {
                        sendMacros("UEFI Setup", inputController.buildEnterBios())
                        if (node != null && fleetClient != null) {
                            scope.launch(Dispatchers.IO) {
                                fleetClient.rpaEnterBios(node.id)
                            }
                            dispatchKvmDisplayAction(actionId)
                        }
                    }
                    "btn-refresh" -> {
                        refreshNodeDisplayIr()
                        if (fleetClient != null) {
                            dispatchKvmDisplayAction(actionId)
                        } else {
                            lastMacroStatus = "Display IR refreshed (preview)"
                        }
                    }
                    "btn-kvm" -> {
                        lastMacroStatus = "KVM active for ${node?.name ?: "preview"}"
                        if (fleetClient != null) {
                            dispatchKvmDisplayAction(actionId)
                        }
                    }
                    else -> dispatchKvmDisplayAction(actionId)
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
            title = { Text("Host Clipboard Sync") },
            text = {
                Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    OutlinedTextField(
                        value = clipboardInputText,
                        onValueChange = { clipboardInputText = it },
                        label = { Text("Clipboard text") },
                        modifier = Modifier.fillMaxWidth(),
                    )
                    if (!clipboardSyncStatus.isNullOrBlank()) {
                        Text(
                            text = clipboardSyncStatus.orEmpty(),
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        OutlinedButton(
                            onClick = {
                                val pasted = clipboardManager.getText()?.text.orEmpty()
                                clipboardInputText = pasted
                                clipboardSyncStatus = "Pasted ${pasted.length} chars from Android clipboard"
                            },
                            modifier = Modifier.weight(1f),
                        ) {
                            Text("Paste Local")
                        }
                        OutlinedButton(
                            onClick = {
                                clipboardManager.setText(AnnotatedString(clipboardInputText))
                                clipboardSyncStatus = "Copied ${clipboardInputText.length} chars to Android clipboard"
                            },
                            enabled = clipboardInputText.isNotEmpty(),
                            modifier = Modifier.weight(1f),
                        ) {
                            Text("Copy Local")
                        }
                    }
                    OutlinedButton(
                        onClick = {
                            val targetNode = node
                            if (fleetClient == null || targetNode == null) {
                                clipboardSyncStatus = "Controller not enrolled or no node selected"
                                return@OutlinedButton
                            }
                            isSyncingClipboard = true
                            clipboardSyncStatus = "Fetching clipboard from ${targetNode.name}..."
                            scope.launch {
                                val result = withContext(Dispatchers.IO) {
                                    fleetClient.fetchRemoteClipboard(targetNode.id)
                                }
                                isSyncingClipboard = false
                                result.fold(
                                    onSuccess = { remoteText ->
                                        clipboardInputText = remoteText
                                        clipboardManager.setText(AnnotatedString(remoteText))
                                        clipboardSyncStatus = "Fetched ${remoteText.length} chars from ${targetNode.name}"
                                        lastMacroStatus = "Clipboard fetched from ${targetNode.name}"
                                    },
                                    onFailure = { err ->
                                        clipboardSyncStatus = "Fetch failed: ${err.message}"
                                    },
                                )
                            }
                        },
                        enabled = !isSyncingClipboard,
                        modifier = Modifier.fillMaxWidth(),
                    ) {
                        Text("Fetch from Host")
                    }
                }
            },
            confirmButton = {
                Button(
                    enabled = !isSyncingClipboard,
                    onClick = {
                        sendTextPayload("clipboard", clipboardInputText)
                        val client = fleetClient
                        if (client == null) {
                            lastMacroStatus = "Clipboard sent via KVM session"
                            showClipboardDialog = false
                            return@Button
                        }
                        isSyncingClipboard = true
                        clipboardSyncStatus = "Sending clipboard to host..."
                        scope.launch {
                            val result = withContext(Dispatchers.IO) {
                                client.pushClipboardText(clipboardInputText)
                            }
                            isSyncingClipboard = false
                            result.fold(
                                onSuccess = {
                                    lastMacroStatus = "Clipboard sent to host"
                                    showClipboardDialog = false
                                },
                                onFailure = { err ->
                                    clipboardSyncStatus = "Send failed: ${err.message}"
                                },
                            )
                        }
                    },
                ) {
                    Text("Send to Host")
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
private fun ApprovalsScreen(fleetClient: ControllerFleetClient?) {
    val scope = rememberCoroutineScope()
    var pending by remember { mutableStateOf<List<PendingApproval>>(emptyList()) }
    var isLoading by remember { mutableStateOf(false) }
    var isMutating by remember { mutableStateOf(false) }
    var agentPaused by remember { mutableStateOf(false) }
    var statusMessage by remember { mutableStateOf<String?>(null) }

    fun refreshApprovals() {
        if (fleetClient == null) {
            pending = emptyList()
            statusMessage = "Controller not enrolled (offline)"
            return
        }
        scope.launch {
            isLoading = true
            val result = withContext(Dispatchers.IO) { fleetClient.listPendingApprovals() }
            result.fold(
                onSuccess = { fetched ->
                    pending = fetched
                    statusMessage = if (fetched.isEmpty()) {
                        "No pending approvals"
                    } else {
                        "${fetched.size} pending approval(s)"
                    }
                },
                onFailure = { err ->
                    statusMessage = "Refresh failed: ${err.message}"
                },
            )
            isLoading = false
        }
    }

    fun submitDecision(item: PendingApproval, decision: ApprovalDecision) {
        if (fleetClient == null) return
        scope.launch {
            isMutating = true
            val result = withContext(Dispatchers.IO) {
                fleetClient.decideApproval(item.id, decision)
            }
            result.fold(
                onSuccess = {
                    pending = pending.filterNot { it.id == item.id }
                    statusMessage = "${decision.wireValue} sent for ${item.id}"
                },
                onFailure = { err ->
                    statusMessage = "Decision failed: ${err.message}"
                },
            )
            isMutating = false
        }
    }

    fun toggleAgentPaused() {
        if (fleetClient == null) return
        val targetPaused = !agentPaused
        scope.launch {
            isMutating = true
            val result = withContext(Dispatchers.IO) {
                fleetClient.setAgentPaused(targetPaused)
            }
            result.fold(
                onSuccess = {
                    agentPaused = targetPaused
                    statusMessage = if (targetPaused) "ozma-agent paused" else "ozma-agent resumed"
                },
                onFailure = { err ->
                    statusMessage = "Agent toggle failed: ${err.message}"
                },
            )
            isMutating = false
        }
    }

    LaunchedEffect(fleetClient) {
        refreshApprovals()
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
                Text("Agent Approvals (${pending.size})", style = MaterialTheme.typography.titleMedium)
                if (statusMessage != null) {
                    Text(
                        statusMessage.orEmpty(),
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            }
            OutlinedButton(onClick = { refreshApprovals() }, enabled = !isLoading) {
                if (isLoading) {
                    CircularProgressIndicator(modifier = Modifier.size(16.dp), strokeWidth = 2.dp)
                } else {
                    Icon(Icons.Default.Refresh, contentDescription = "Refresh approvals", modifier = Modifier.size(18.dp))
                }
                Spacer(Modifier.width(6.dp))
                Text("Refresh")
            }
        }

        Card(modifier = Modifier.fillMaxWidth()) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(14.dp),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Column(modifier = Modifier.weight(1f)) {
                    Text("ozma-agent Execution", style = MaterialTheme.typography.titleSmall)
                    Text(
                        if (agentPaused) "Paused — new autonomous actions halted" else "Active — requesting approval for gated actions",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
                Spacer(Modifier.width(12.dp))
                OutlinedButton(
                    onClick = { toggleAgentPaused() },
                    enabled = fleetClient != null && !isMutating,
                ) {
                    Icon(
                        if (agentPaused) Icons.Default.PlayArrow else Icons.Default.Pause,
                        contentDescription = if (agentPaused) "Resume agent" else "Pause agent",
                        modifier = Modifier.size(18.dp),
                    )
                    Spacer(Modifier.width(6.dp))
                    Text(if (agentPaused) "Resume" else "Pause")
                }
            }
        }

        if (fleetClient == null) {
            Card(modifier = Modifier.fillMaxWidth()) {
                Column(modifier = Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    Text("Controller Not Enrolled", style = MaterialTheme.typography.titleSmall)
                    Text(
                        "Enroll this phone in the Enroll QR tab to receive live ozma-agent approval requests and control agent execution.",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            }
        } else if (pending.isEmpty() && !isLoading) {
            Card(modifier = Modifier.fillMaxWidth()) {
                Column(modifier = Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    Text("No Pending Approvals", style = MaterialTheme.typography.titleSmall)
                    Text(
                        "All ozma-agent action requests have been resolved.",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            }
        } else {
            LazyColumn(
                modifier = Modifier.fillMaxSize(),
                verticalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                items(pending, key = { it.id }) { item ->
                    Card(modifier = Modifier.fillMaxWidth()) {
                        Column(modifier = Modifier.padding(16.dp)) {
                            Text(
                                buildString {
                                    append(item.agentName)
                                    if (item.workstation.isNotBlank()) {
                                        append(" @ ${item.workstation}")
                                    }
                                },
                                style = MaterialTheme.typography.titleMedium,
                            )
                            Text(item.actionSummary, style = MaterialTheme.typography.bodyMedium)
                            if (!item.createdAt.isNullOrBlank()) {
                                Text(
                                    item.createdAt,
                                    style = MaterialTheme.typography.labelSmall,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                )
                            }
                            Spacer(Modifier.height(10.dp))
                            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                                Button(
                                    onClick = { submitDecision(item, ApprovalDecision.APPROVE) },
                                    enabled = !isMutating,
                                ) {
                                    Text("Approve")
                                }
                                OutlinedButton(
                                    onClick = { submitDecision(item, ApprovalDecision.ALWAYS_ALLOW) },
                                    enabled = !isMutating,
                                ) {
                                    Text("Always Allow")
                                }
                                OutlinedButton(
                                    onClick = { submitDecision(item, ApprovalDecision.DENY) },
                                    enabled = !isMutating,
                                ) {
                                    Text("Deny")
                                }
                            }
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
    enrollmentStatus: String?,
    isEnrolling: Boolean,
    onEnrollRequested: (String) -> Unit,
    fleetClient: ControllerFleetClient?,
) {
    val context = LocalContext.current
    val clipboard = LocalClipboardManager.current
    val scope = rememberCoroutineScope()

    var uriText by remember(initialUri) { mutableStateOf(initialUri) }
    var showCameraPreview by remember { mutableStateOf(false) }
    var cameraError by remember { mutableStateOf<String?>(null) }
    var isOnboardingNode by remember { mutableStateOf(false) }
    var nodeOnboardStatus by remember { mutableStateOf<String?>(null) }
    var hasCameraPermission by remember {
        mutableStateOf(
            ContextCompat.checkSelfPermission(context, Manifest.permission.CAMERA) ==
                PackageManager.PERMISSION_GRANTED,
        )
    }

    val cameraPermissionLauncher = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.RequestPermission(),
    ) { granted ->
        hasCameraPermission = granted
        if (granted) {
            showCameraPreview = true
            cameraError = null
        } else {
            cameraError = "Camera permission denied; paste QR or tap NFC tag instead."
        }
    }

    val classified = remember(uriText) {
        if (uriText.isBlank()) null else QrAndNfcOnboarding.classifyAndParse(uriText.trim())
    }

    LazyColumn(
        modifier = Modifier
            .fillMaxSize()
            .padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        item {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    "QR / NFC Onboarding",
                    style = MaterialTheme.typography.titleMedium,
                )
                OutlinedButton(
                    onClick = {
                        if (showCameraPreview) {
                            showCameraPreview = false
                        } else if (hasCameraPermission) {
                            showCameraPreview = true
                        } else {
                            cameraPermissionLauncher.launch(Manifest.permission.CAMERA)
                        }
                    },
                ) {
                    Icon(
                        Icons.Default.QrCodeScanner,
                        contentDescription = "Camera preview",
                        modifier = Modifier.size(18.dp),
                    )
                    Spacer(Modifier.width(6.dp))
                    Text(if (showCameraPreview) "Close Camera" else "Camera Preview")
                }
            }
        }

        if (showCameraPreview && hasCameraPermission) {
            item {
                CameraQrPreview(
                    onQrDetected = { decoded ->
                        uriText = decoded
                        showCameraPreview = false
                        cameraError = null
                    },
                    onCameraError = { cameraError = it },
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(210.dp)
                        .clip(RoundedCornerShape(12.dp))
                        .border(1.dp, MaterialTheme.colorScheme.outlineVariant, RoundedCornerShape(12.dp)),
                )
            }
        }

        if (cameraError != null) {
            item {
                Text(
                    cameraError.orEmpty(),
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.error,
                )
            }
        }

        item {
            OutlinedTextField(
                value = uriText,
                onValueChange = { uriText = it },
                label = { Text("ozma-enroll://v1/..., ozma-node-enroll://v1/..., or JSON token") },
                trailingIcon = {
                    IconButton(onClick = {
                        val clipText = clipboard.getText()?.text
                        if (!clipText.isNullOrBlank()) {
                            uriText = clipText.trim()
                        }
                    }) {
                        Icon(Icons.Default.ContentPaste, contentDescription = "Paste payload")
                    }
                },
                modifier = Modifier.fillMaxWidth(),
            )
        }

        item {
            classified?.fold(
                onSuccess = { payload ->
                    when (payload) {
                        is OnboardingPayload.PhoneEnrollment -> {
                            Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                                Card(modifier = Modifier.fillMaxWidth()) {
                                    Column(
                                        modifier = Modifier.padding(12.dp),
                                        verticalArrangement = Arrangement.spacedBy(4.dp),
                                    ) {
                                        Text("Phone Enrollment Payload", style = MaterialTheme.typography.titleSmall)
                                        Text("Endpoint: ${payload.parsed.endpoint}", style = MaterialTheme.typography.bodySmall)
                                        Text(
                                            "Fingerprint: ${payload.parsed.controllerFingerprint.take(16)}...",
                                            style = MaterialTheme.typography.bodySmall,
                                        )
                                    }
                                }
                                Button(
                                    onClick = { onEnrollRequested(payload.rawUri) },
                                    enabled = !isEnrolling,
                                ) {
                                    if (isEnrolling) {
                                        CircularProgressIndicator(
                                            modifier = Modifier.size(16.dp),
                                            strokeWidth = 2.dp,
                                        )
                                        Spacer(Modifier.width(8.dp))
                                    }
                                    Text("Enroll This Phone")
                                }
                            }
                        }
                        is OnboardingPayload.NodeOrDisplayStick -> {
                            Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                                Card(modifier = Modifier.fillMaxWidth()) {
                                    Column(
                                        modifier = Modifier.padding(12.dp),
                                        verticalArrangement = Arrangement.spacedBy(4.dp),
                                    ) {
                                        Text(
                                            "Display Stick / Node Onboarding",
                                            style = MaterialTheme.typography.titleSmall,
                                        )
                                        Text(
                                            "Format: ${
                                                if (payload.sourceFormat == NodeOnboardingFormat.NODE_ENROLL_URI) {
                                                    "ozma-node-enroll URI"
                                                } else {
                                                    "JSON Onboarding Token"
                                                }
                                            }",
                                            style = MaterialTheme.typography.bodySmall,
                                        )
                                        if (!payload.nodeName.isNullOrBlank()) {
                                            Text("Node: ${payload.nodeName}", style = MaterialTheme.typography.bodySmall)
                                        }
                                        if (!payload.hardwareTarget.isNullOrBlank()) {
                                            Text("Target: ${payload.hardwareTarget}", style = MaterialTheme.typography.bodySmall)
                                        }
                                        if (!payload.endpoint.isNullOrBlank()) {
                                            Text("Endpoint: ${payload.endpoint}", style = MaterialTheme.typography.bodySmall)
                                        }
                                    }
                                }
                                Button(
                                    enabled = fleetClient != null && !isOnboardingNode,
                                    onClick = {
                                        scope.launch {
                                            isOnboardingNode = true
                                            nodeOnboardStatus = null
                                            val result = withContext(Dispatchers.IO) {
                                                fleetClient!!.onboardNodeOrDisplayStick(payload.rawPayload)
                                            }
                                            result.fold(
                                                onSuccess = { resp ->
                                                    val label = resp.name ?: resp.nodeId ?: "node"
                                                    nodeOnboardStatus = "Onboarded $label (${resp.status})"
                                                },
                                                onFailure = { err ->
                                                    nodeOnboardStatus = "Node onboarding failed: ${err.message}"
                                                },
                                            )
                                            isOnboardingNode = false
                                        }
                                    },
                                ) {
                                    if (isOnboardingNode) {
                                        CircularProgressIndicator(
                                            modifier = Modifier.size(16.dp),
                                            strokeWidth = 2.dp,
                                        )
                                        Spacer(Modifier.width(8.dp))
                                    }
                                    Text("Onboard Display Stick / Node")
                                }
                                if (fleetClient == null) {
                                    Text(
                                        "Enroll this phone first before onboarding a Display Stick or SBC node.",
                                        style = MaterialTheme.typography.bodySmall,
                                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    )
                                }
                            }
                        }
                    }
                },
                onFailure = { err ->
                    Text(
                        "Invalid payload: ${err.message}",
                        color = MaterialTheme.colorScheme.error,
                        style = MaterialTheme.typography.bodySmall,
                    )
                },
            )
        }

        val combinedStatus = nodeOnboardStatus ?: enrollmentStatus
        if (!combinedStatus.isNullOrBlank()) {
            item {
                Card(modifier = Modifier.fillMaxWidth()) {
                    Text(
                        combinedStatus,
                        style = MaterialTheme.typography.bodySmall,
                        modifier = Modifier.padding(12.dp),
                    )
                }
            }
        }
    }
}

@Composable
private fun CameraQrPreview(
    onQrDetected: (String) -> Unit,
    onCameraError: (String) -> Unit,
    modifier: Modifier = Modifier,
) {
    val context = LocalContext.current
    val lifecycleOwner = LocalLifecycleOwner.current
    val previewView = remember(context) { PreviewView(context) }
    val latestOnQrDetected by rememberUpdatedState(onQrDetected)
    val latestOnCameraError by rememberUpdatedState(onCameraError)
    val analysisExecutor = remember { Executors.newSingleThreadExecutor() }

    DisposableEffect(Unit) {
        onDispose {
            analysisExecutor.shutdown()
        }
    }

    DisposableEffect(lifecycleOwner, previewView) {
        val cameraProviderFuture = ProcessCameraProvider.getInstance(context)
        var boundProvider: ProcessCameraProvider? = null
        val mainExecutor = ContextCompat.getMainExecutor(context)
        var delivered = false
        val listener = Runnable {
            try {
                val provider = cameraProviderFuture.get()
                boundProvider = provider
                val preview = Preview.Builder().build().apply {
                    setSurfaceProvider(previewView.surfaceProvider)
                }
                val imageAnalysis = ImageAnalysis.Builder()
                    .setBackpressureStrategy(ImageAnalysis.STRATEGY_KEEP_ONLY_LATEST)
                    .build()
                    .apply {
                        setAnalyzer(
                            analysisExecutor,
                            QrImageAnalyzer { decoded ->
                                mainExecutor.execute {
                                    if (!delivered) {
                                        delivered = true
                                        latestOnQrDetected(decoded)
                                    }
                                }
                            },
                        )
                    }
                provider.unbindAll()
                provider.bindToLifecycle(
                    lifecycleOwner,
                    CameraSelector.DEFAULT_BACK_CAMERA,
                    preview,
                    imageAnalysis,
                )
            } catch (e: Exception) {
                latestOnCameraError("Camera preview unavailable: ${e.message}")
            }
        }
        cameraProviderFuture.addListener(listener, mainExecutor)
        onDispose {
            runCatching { boundProvider?.unbindAll() }
        }
    }

    AndroidView(
        factory = { previewView },
        modifier = modifier,
    )
}

@Composable
private fun DevicesScreen(
    mobileClient: MobileEnrollmentClient?,
    fleetClient: ControllerFleetClient?,
    controllerUrl: String,
) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    val usbProvisioner = remember(context) { UsbOtgProvisioner(context) }
    var usbDevices by remember { mutableStateOf<List<EnumeratedUsbDevice>>(emptyList()) }
    var usbStatusMessage by remember { mutableStateOf<String?>(null) }
    var activeSerialDevice by remember { mutableStateOf<EnumeratedUsbDevice?>(null) }

    var devices by remember { mutableStateOf<List<MobileDeviceInfo>>(emptyList()) }
    var isLoading by remember { mutableStateOf(false) }
    var isRevoking by remember { mutableStateOf(false) }
    var statusMessage by remember { mutableStateOf<String?>(null) }
    var deviceToRevoke by remember { mutableStateOf<MobileDeviceInfo?>(null) }

    var cameraNodeEnabled by remember { mutableStateOf(true) }
    var micNodeEnabled by remember { mutableStateOf(true) }
    var uac2NodeEnabled by remember { mutableStateOf(false) }
    var isRegisteringPhoneNode by remember { mutableStateOf(false) }
    var phoneNodeStatus by remember { mutableStateOf<String?>(null) }

    var hasMicPermission by remember {
        mutableStateOf(
            ContextCompat.checkSelfPermission(context, Manifest.permission.RECORD_AUDIO) ==
                PackageManager.PERMISSION_GRANTED,
        )
    }
    val audioCapture = remember { PhoneAudioCapture() }
    val audioUplinkQueue = remember { PhoneAudioUplinkQueue() }
    val micFrameCounter = remember { AtomicLong(0L) }
    var isMicCapturing by remember { mutableStateOf(false) }
    var capturedAudioFrames by remember { mutableLongStateOf(0L) }
    var uplinkSentFrames by remember { mutableLongStateOf(0L) }
    var uplinkDroppedFrames by remember { mutableLongStateOf(0L) }
    var uplinkQueuedFrames by remember { mutableIntStateOf(0) }
    var micCaptureStatus by remember { mutableStateOf<String?>(null) }
    var uplinkStatus by remember { mutableStateOf<String?>(null) }

    val lifecycleOwner = LocalLifecycleOwner.current
    var keepAliveServiceEnabled by remember { mutableStateOf(PhoneNodeService.isRunning) }
    var hasCameraPermission by remember {
        mutableStateOf(
            ContextCompat.checkSelfPermission(context, Manifest.permission.CAMERA) ==
                PackageManager.PERMISSION_GRANTED,
        )
    }
    val videoUplinkQueue = remember { PhoneVideoUplinkQueue() }
    val videoFrameCounter = remember { AtomicLong(0L) }
    val cameraExecutor = remember { Executors.newSingleThreadExecutor() }
    var isCameraCapturing by remember { mutableStateOf(false) }
    var capturedVideoFrames by remember { mutableLongStateOf(0L) }
    var videoSentFrames by remember { mutableLongStateOf(0L) }
    var videoDroppedFrames by remember { mutableLongStateOf(0L) }
    var videoQueuedFrames by remember { mutableIntStateOf(0) }
    var cameraCaptureStatus by remember { mutableStateOf<String?>(null) }
    var videoUplinkStatus by remember { mutableStateOf<String?>(null) }

    val activePhoneNodeId = remember(devices) {
        val activeDevice = devices.firstOrNull { !it.revoked }
        val fallbackModel = Build.MODEL
            .lowercase()
            .replace(Regex("[^a-z0-9]+"), "-")
            .trim('-')
            .ifEmpty { "android" }
        activeDevice?.id?.takeIf { it.isNotBlank() } ?: "phone-$fallbackModel"
    }

    fun startMicCapture() {
        if (isMicCapturing) return
        micFrameCounter.set(0L)
        audioUplinkQueue.reset()
        capturedAudioFrames = 0L
        uplinkSentFrames = 0L
        uplinkDroppedFrames = 0L
        uplinkQueuedFrames = 0
        uplinkStatus = null
        runCatching {
            audioCapture.start { frame ->
                val count = micFrameCounter.incrementAndGet()
                audioUplinkQueue.enqueue(frame)
                val queued = audioUplinkQueue.queuedCount
                val dropped = audioUplinkQueue.droppedCount
                scope.launch {
                    capturedAudioFrames = count
                    uplinkQueuedFrames = queued
                    uplinkDroppedFrames = dropped
                }
            }
        }.fold(
            onSuccess = {
                isMicCapturing = true
                micCaptureStatus = "Live 48 kHz stereo PCM capture active"
            },
            onFailure = { err ->
                isMicCapturing = false
                micCaptureStatus = "Mic capture failed: ${err.message}"
            },
        )
    }

    fun stopMicCapture() {
        audioCapture.stop()
        audioUplinkQueue.clear()
        uplinkQueuedFrames = 0
        isMicCapturing = false
        micCaptureStatus = "Mic capture stopped ($capturedAudioFrames frames)"
    }

    LaunchedEffect(isMicCapturing, fleetClient, activePhoneNodeId) {
        if (!isMicCapturing) return@LaunchedEffect
        if (fleetClient == null) {
            uplinkStatus = "Local capture only (enroll controller for audio uplink)"
            return@LaunchedEffect
        }
        uplinkStatus = "Connecting audio uplink to $activePhoneNodeId..."
        while (isActive && isMicCapturing) {
            val frame = audioUplinkQueue.dequeue()
            if (frame == null) {
                delay(20)
                continue
            }
            val payloadJson = audioUplinkQueue.buildUplinkPayloadJson(activePhoneNodeId, frame)
            val result = withContext(Dispatchers.IO) {
                fleetClient.pushPhoneAudioFrame(activePhoneNodeId, payloadJson)
            }
            uplinkQueuedFrames = audioUplinkQueue.queuedCount
            result.fold(
                onSuccess = {
                    val sent = audioUplinkQueue.markSent()
                    uplinkSentFrames = sent
                    uplinkStatus = "Uplink active -> $activePhoneNodeId ($sent sent)"
                },
                onFailure = { err ->
                    uplinkStatus = "Uplink error: ${err.message}"
                    delay(100)
                },
            )
        }
    }

    val micPermissionLauncher = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.RequestPermission(),
    ) { granted ->
        hasMicPermission = granted
        if (granted) {
            startMicCapture()
        } else {
            micCaptureStatus = "Microphone permission denied"
        }
    }

    DisposableEffect(audioCapture) {
        onDispose {
            audioCapture.stop()
        }
    }

    fun startCameraCapture() {
        if (isCameraCapturing) return
        videoFrameCounter.set(0L)
        videoUplinkQueue.reset()
        capturedVideoFrames = 0L
        videoSentFrames = 0L
        videoDroppedFrames = 0L
        videoQueuedFrames = 0
        videoUplinkStatus = null
        isCameraCapturing = true
        cameraCaptureStatus = "Camera JPEG uplink active (5 fps max)"
    }

    fun stopCameraCapture() {
        isCameraCapturing = false
        videoUplinkQueue.clear()
        videoQueuedFrames = 0
        cameraCaptureStatus = "Camera uplink stopped ($capturedVideoFrames frames)"
    }

    val cameraPermissionLauncher = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.RequestPermission(),
    ) { granted ->
        hasCameraPermission = granted
        if (granted) {
            startCameraCapture()
        } else {
            cameraCaptureStatus = "Camera permission denied"
        }
    }

    DisposableEffect(Unit) {
        onDispose {
            cameraExecutor.shutdown()
        }
    }

    DisposableEffect(isCameraCapturing, lifecycleOwner) {
        if (!isCameraCapturing) {
            onDispose { }
        } else {
            val cameraProviderFuture = ProcessCameraProvider.getInstance(context)
            var boundProvider: ProcessCameraProvider? = null
            val mainExecutor = ContextCompat.getMainExecutor(context)
            val listener = Runnable {
                try {
                    val provider = cameraProviderFuture.get()
                    boundProvider = provider
                    val imageAnalysis = ImageAnalysis.Builder()
                        .setBackpressureStrategy(ImageAnalysis.STRATEGY_KEEP_ONLY_LATEST)
                        .build()
                        .apply {
                            setAnalyzer(
                                cameraExecutor,
                                PhoneCameraAnalyzer(
                                    uplinkQueue = videoUplinkQueue,
                                    onFrameQueued = { _, _, _, _ ->
                                        val count = videoFrameCounter.incrementAndGet()
                                        val queued = videoUplinkQueue.queuedCount
                                        val dropped = videoUplinkQueue.droppedCount
                                        scope.launch {
                                            capturedVideoFrames = count
                                            videoQueuedFrames = queued
                                            videoDroppedFrames = dropped
                                        }
                                    },
                                ),
                            )
                        }
                    provider.unbindAll()
                    provider.bindToLifecycle(
                        lifecycleOwner,
                        CameraSelector.DEFAULT_BACK_CAMERA,
                        imageAnalysis,
                    )
                } catch (e: Exception) {
                    isCameraCapturing = false
                    cameraCaptureStatus = "Camera capture failed: ${e.message}"
                }
            }
            cameraProviderFuture.addListener(listener, mainExecutor)
            onDispose {
                runCatching { boundProvider?.unbindAll() }
            }
        }
    }

    LaunchedEffect(isCameraCapturing, fleetClient, activePhoneNodeId) {
        if (!isCameraCapturing) return@LaunchedEffect
        if (fleetClient == null) {
            videoUplinkStatus = "Local camera capture only (enroll controller for video uplink)"
            return@LaunchedEffect
        }
        videoUplinkStatus = "Connecting camera uplink to $activePhoneNodeId..."
        while (isActive && isCameraCapturing) {
            val frame = videoUplinkQueue.dequeue()
            if (frame == null) {
                delay(50)
                continue
            }
            val payloadJson = videoUplinkQueue.buildUplinkPayloadJson(activePhoneNodeId, frame)
            val result = withContext(Dispatchers.IO) {
                fleetClient.pushPhoneVideoFrame(activePhoneNodeId, payloadJson)
            }
            videoQueuedFrames = videoUplinkQueue.queuedCount
            result.fold(
                onSuccess = {
                    val sent = videoUplinkQueue.markSent()
                    videoSentFrames = sent
                    videoUplinkStatus = "Camera uplink active -> $activePhoneNodeId ($sent sent)"
                },
                onFailure = { err ->
                    videoUplinkStatus = "Camera uplink error: ${err.message}"
                    delay(150)
                },
            )
        }
    }

    fun scanUsbHardware() {
        if (!usbProvisioner.isUsbHostSupported()) {
            usbDevices = emptyList()
            usbStatusMessage = "USB OTG host service unavailable on this device"
            return
        }
        val found = usbProvisioner.enumerateDevices()
        usbDevices = found
        val matchedCount = found.count { it.match != null }
        usbStatusMessage = when {
            found.isEmpty() -> "No USB OTG devices attached"
            matchedCount > 0 -> "Found ${found.size} USB device(s) ($matchedCount Ozma-compatible)"
            else -> "Found ${found.size} USB device(s) (no recognized SBC/KVM/UART targets)"
        }
    }

    fun refreshDevices() {
        if (mobileClient == null) {
            devices = emptyList()
            statusMessage = "Controller not enrolled (offline)"
            return
        }
        scope.launch {
            isLoading = true
            val result = withContext(Dispatchers.IO) { mobileClient.listDevices() }
            result.fold(
                onSuccess = { fetched ->
                    devices = fetched
                    statusMessage = "Loaded ${fetched.size} device(s)"
                },
                onFailure = { err ->
                    statusMessage = "Refresh failed: ${err.message}"
                },
            )
            isLoading = false
        }
    }

    DisposableEffect(context, usbProvisioner) {
        val receiver = object : BroadcastReceiver() {
            override fun onReceive(ctx: Context?, intent: Intent?) {
                when (intent?.action) {
                    UsbOtgProvisioner.ACTION_USB_PERMISSION -> {
                        val granted = intent.getBooleanExtra(UsbManager.EXTRA_PERMISSION_GRANTED, false)
                        usbStatusMessage = if (granted) {
                            "USB OTG permission granted"
                        } else {
                            "USB OTG permission denied"
                        }
                        usbDevices = usbProvisioner.enumerateDevices()
                    }
                    UsbManager.ACTION_USB_DEVICE_ATTACHED,
                    UsbManager.ACTION_USB_DEVICE_DETACHED,
                    -> scanUsbHardware()
                }
            }
        }
        val filter = IntentFilter().apply {
            addAction(UsbOtgProvisioner.ACTION_USB_PERMISSION)
            addAction(UsbManager.ACTION_USB_DEVICE_ATTACHED)
            addAction(UsbManager.ACTION_USB_DEVICE_DETACHED)
        }
        ContextCompat.registerReceiver(context, receiver, filter, ContextCompat.RECEIVER_NOT_EXPORTED)
        onDispose {
            runCatching { context.unregisterReceiver(receiver) }
        }
    }

    LaunchedEffect(mobileClient) {
        refreshDevices()
        scanUsbHardware()
    }

    LazyColumn(
        modifier = Modifier
            .fillMaxSize()
            .padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        item(key = "usb-otg-hardware") {
            UsbOtgHardwareCard(
                devices = usbDevices,
                statusMessage = usbStatusMessage,
                onScan = { scanUsbHardware() },
                onRequestPermission = { dev ->
                    val requested = usbProvisioner.requestPermission(dev.device)
                    if (!requested) {
                        usbStatusMessage = "USB OTG host service unavailable"
                    }
                },
                onOpenSerial = { dev ->
                    activeSerialDevice = dev
                },
            )
        }

        item(key = "phone-as-node") {
            Card(modifier = Modifier.fillMaxWidth()) {
                Column(
                    modifier = Modifier.padding(16.dp),
                    verticalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    Text("Phone as Ozma Node", style = MaterialTheme.typography.titleMedium)
                    Text(
                        "Register this phone on the controller mesh with optional camera, microphone, or USB UAC2 audio ports.",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                    Row(
                        modifier = Modifier.horizontalScroll(rememberScrollState()),
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        FilterChip(
                            selected = cameraNodeEnabled,
                            onClick = { cameraNodeEnabled = !cameraNodeEnabled },
                            label = { Text("Camera") },
                        )
                        FilterChip(
                            selected = micNodeEnabled,
                            onClick = { micNodeEnabled = !micNodeEnabled },
                            label = { Text("Microphone") },
                        )
                        FilterChip(
                            selected = uac2NodeEnabled,
                            onClick = { uac2NodeEnabled = !uac2NodeEnabled },
                            label = { Text("USB UAC2") },
                        )
                    }
                    Button(
                        enabled = fleetClient != null && !isRegisteringPhoneNode,
                        onClick = {
                            scope.launch {
                                isRegisteringPhoneNode = true
                                phoneNodeStatus = null
                                val activeDevice = devices.firstOrNull { !it.revoked }
                                val fallbackModel = Build.MODEL
                                    .lowercase()
                                    .replace(Regex("[^a-z0-9]+"), "-")
                                    .trim('-')
                                    .ifEmpty { "android" }
                                val deviceId = activeDevice?.id?.takeIf { it.isNotBlank() }
                                    ?: "phone-$fallbackModel"
                                val meshIp = activeDevice?.assignedIp
                                    ?.substringBefore('/')
                                    ?.takeIf { it.isNotBlank() }
                                    ?: "10.202.0.2"
                                val payloadJson = buildPhoneNodeRegistrationPayload(
                                    deviceId = deviceId,
                                    meshIp = meshIp,
                                    cameraEnabled = cameraNodeEnabled,
                                    micEnabled = micNodeEnabled,
                                    uac2Enabled = uac2NodeEnabled,
                                )
                                val result = withContext(Dispatchers.IO) {
                                    fleetClient!!.registerPhoneNode(payloadJson)
                                }
                                result.fold(
                                    onSuccess = {
                                        phoneNodeStatus = "Registered phone node $deviceId ($meshIp)"
                                    },
                                    onFailure = { err ->
                                        phoneNodeStatus = "Phone node registration failed: ${err.message}"
                                    },
                                )
                                isRegisteringPhoneNode = false
                            }
                        },
                    ) {
                        if (isRegisteringPhoneNode) {
                            CircularProgressIndicator(
                                modifier = Modifier.size(16.dp),
                                strokeWidth = 2.dp,
                            )
                            Spacer(Modifier.width(8.dp))
                        }
                        Text("Register Phone as Node")
                    }
                    if (fleetClient == null) {
                        Text(
                            "Enroll this phone first to register it as a controller node.",
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                    if (!phoneNodeStatus.isNullOrBlank()) {
                        Text(
                            phoneNodeStatus.orEmpty(),
                            style = MaterialTheme.typography.bodySmall,
                        )
                    }
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        OutlinedButton(
                            onClick = {
                                if (isMicCapturing) {
                                    stopMicCapture()
                                } else if (hasMicPermission) {
                                    startMicCapture()
                                } else {
                                    micPermissionLauncher.launch(Manifest.permission.RECORD_AUDIO)
                                }
                            },
                        ) {
                            Icon(
                                imageVector = if (isMicCapturing) Icons.Default.MicOff else Icons.Default.Mic,
                                contentDescription = null,
                                modifier = Modifier.size(18.dp),
                            )
                            Spacer(Modifier.width(6.dp))
                            Text(
                                when {
                                    isMicCapturing -> "Stop Live Mic"
                                    hasMicPermission -> "Start Live Mic"
                                    else -> "Grant Mic & Capture"
                                },
                            )
                        }
                        Surface(
                            shape = RoundedCornerShape(12.dp),
                            color = MaterialTheme.colorScheme.surfaceVariant,
                        ) {
                            Text(
                                "Frames: $capturedAudioFrames • Sent: $uplinkSentFrames • Q: $uplinkQueuedFrames • Drop: $uplinkDroppedFrames",
                                style = MaterialTheme.typography.labelSmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                                modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp),
                            )
                        }
                    }
                    if (!micCaptureStatus.isNullOrBlank()) {
                        Text(
                            micCaptureStatus.orEmpty(),
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                    if (!uplinkStatus.isNullOrBlank()) {
                        Text(
                            uplinkStatus.orEmpty(),
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        OutlinedButton(
                            onClick = {
                                if (isCameraCapturing) {
                                    stopCameraCapture()
                                } else if (hasCameraPermission) {
                                    startCameraCapture()
                                } else {
                                    cameraPermissionLauncher.launch(Manifest.permission.CAMERA)
                                }
                            },
                        ) {
                            Icon(
                                imageVector = if (isCameraCapturing) Icons.Default.VideocamOff else Icons.Default.Videocam,
                                contentDescription = null,
                                modifier = Modifier.size(18.dp),
                            )
                            Spacer(Modifier.width(6.dp))
                            Text(
                                when {
                                    isCameraCapturing -> "Stop Camera Uplink"
                                    hasCameraPermission -> "Start Camera Uplink"
                                    else -> "Grant Camera & Capture"
                                },
                            )
                        }
                        Surface(
                            shape = RoundedCornerShape(12.dp),
                            color = MaterialTheme.colorScheme.surfaceVariant,
                        ) {
                            Text(
                                "Camera: $capturedVideoFrames • Sent: $videoSentFrames • Q: $videoQueuedFrames • Drop: $videoDroppedFrames",
                                style = MaterialTheme.typography.labelSmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                                modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp),
                            )
                        }
                    }
                    if (!cameraCaptureStatus.isNullOrBlank()) {
                        Text(
                            cameraCaptureStatus.orEmpty(),
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                    if (!videoUplinkStatus.isNullOrBlank()) {
                        Text(
                            videoUplinkStatus.orEmpty(),
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Column(modifier = Modifier.weight(1f)) {
                            Text("Keep Alive Service", style = MaterialTheme.typography.bodyMedium)
                            Text(
                                if (keepAliveServiceEnabled) {
                                    "Foreground connected-device service active"
                                } else {
                                    "Keep phone node uplinks alive in background"
                                },
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        }
                        Switch(
                            checked = keepAliveServiceEnabled,
                            onCheckedChange = { enabled ->
                                keepAliveServiceEnabled = enabled
                                if (enabled) {
                                    PhoneNodeService.start(context, activePhoneNodeId)
                                } else {
                                    PhoneNodeService.stop(context)
                                }
                            },
                        )
                    }
                }
            }
        }

        item(key = "doorbell-widget") {
            DoorbellWidgetCard(
                fleetClient = fleetClient,
                activePhoneNodeId = activePhoneNodeId,
                videoUplinkFrames = videoSentFrames,
                audioUplinkFrames = uplinkSentFrames,
            )
        }

        item(key = "enrolled-devices-header") {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Column(modifier = Modifier.weight(1f)) {
                    Text("Enrolled Devices (${devices.size})", style = MaterialTheme.typography.titleMedium)
                    if (statusMessage != null) {
                        Text(
                            statusMessage.orEmpty(),
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                }
                OutlinedButton(onClick = { refreshDevices() }, enabled = !isLoading) {
                    if (isLoading) {
                        CircularProgressIndicator(modifier = Modifier.size(16.dp), strokeWidth = 2.dp)
                    } else {
                        Icon(Icons.Default.Refresh, contentDescription = "Refresh devices", modifier = Modifier.size(18.dp))
                    }
                    Spacer(Modifier.width(6.dp))
                    Text("Refresh")
                }
            }
        }

        if (mobileClient == null) {
            item(key = "no-active-enrollment") {
                Card(modifier = Modifier.fillMaxWidth()) {
                    Column(modifier = Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                        Text("No Active Enrollment", style = MaterialTheme.typography.titleSmall)
                        Text(
                            "Enroll this phone in the Enroll QR tab to inspect enrolled mobile devices and hardware attestation status.",
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                }
            }
        } else if (devices.isEmpty() && !isLoading) {
            item(key = "no-enrolled-devices") {
                Card(modifier = Modifier.fillMaxWidth()) {
                    Column(modifier = Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                        Text("No Enrolled Devices", style = MaterialTheme.typography.titleSmall)
                        Text(
                            "No mobile devices are currently registered on this controller.",
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                }
            }
        } else {
            items(devices, key = { it.id }) { dev ->
                DeviceCard(
                    device = dev,
                    isRevoking = isRevoking,
                    onRequestRevoke = { deviceToRevoke = dev },
                )
            }
        }
    }

    val target = deviceToRevoke
    if (target != null) {
        AlertDialog(
            onDismissRequest = { if (!isRevoking) deviceToRevoke = null },
            title = { Text("Revoke Device?") },
            text = {
                Text(
                    "Revoke ${target.deviceName} (${target.assignedIp})? Its mTLS client certificate will be invalidated immediately.",
                )
            },
            confirmButton = {
                Button(
                    enabled = !isRevoking && mobileClient != null,
                    onClick = {
                        scope.launch {
                            isRevoking = true
                            val result = withContext(Dispatchers.IO) {
                                mobileClient!!.revokeDevice(target.id)
                            }
                            result.fold(
                                onSuccess = {
                                    devices = devices.map {
                                        if (it.id == target.id) it.copy(revoked = true) else it
                                    }
                                    statusMessage = "Revoked ${target.deviceName}"
                                    deviceToRevoke = null
                                },
                                onFailure = { err ->
                                    statusMessage = "Revoke failed: ${err.message}"
                                    deviceToRevoke = null
                                },
                            )
                            isRevoking = false
                        }
                    },
                ) {
                    Text("Revoke")
                }
            },
            dismissButton = {
                TextButton(
                    enabled = !isRevoking,
                    onClick = { deviceToRevoke = null },
                ) {
                    Text("Cancel")
                }
            },
        )
    }

    activeSerialDevice?.let { serialDev ->
        UsbSerialConsoleDialog(
            device = serialDev,
            controllerUrl = controllerUrl,
            onDismiss = { activeSerialDevice = null },
        )
    }
}

@Composable
private fun DeviceCard(
    device: MobileDeviceInfo,
    isRevoking: Boolean,
    onRequestRevoke: () -> Unit,
) {
    val tierUpper = device.keyBackingTier.uppercase()
    val isHardwareBacked = device.keyBackingTier.equals("strongbox", ignoreCase = true) ||
        device.keyBackingTier.equals("tee", ignoreCase = true)

    Card(modifier = Modifier.fillMaxWidth()) {
        Column(modifier = Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(device.deviceName, style = MaterialTheme.typography.titleMedium)
                Surface(
                    shape = RoundedCornerShape(12.dp),
                    color = if (device.revoked) {
                        MaterialTheme.colorScheme.errorContainer
                    } else {
                        MaterialTheme.colorScheme.primaryContainer
                    },
                ) {
                    Text(
                        if (device.revoked) "Revoked" else "Active",
                        style = MaterialTheme.typography.labelSmall,
                        color = if (device.revoked) {
                            MaterialTheme.colorScheme.onErrorContainer
                        } else {
                            MaterialTheme.colorScheme.onPrimaryContainer
                        },
                        modifier = Modifier.padding(horizontal = 8.dp, vertical = 4.dp),
                    )
                }
            }

            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Surface(
                    shape = RoundedCornerShape(12.dp),
                    color = if (device.keyBackingTier.equals("strongbox", ignoreCase = true)) {
                        MaterialTheme.colorScheme.tertiaryContainer
                    } else {
                        MaterialTheme.colorScheme.secondaryContainer
                    },
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 8.dp, vertical = 4.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        Icon(Icons.Default.Security, contentDescription = null, modifier = Modifier.size(14.dp))
                        Text(tierUpper, style = MaterialTheme.typography.labelSmall)
                    }
                }

                Surface(
                    shape = RoundedCornerShape(12.dp),
                    color = MaterialTheme.colorScheme.surfaceVariant,
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 8.dp, vertical = 4.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        Icon(Icons.Default.VerifiedUser, contentDescription = null, modifier = Modifier.size(14.dp))
                        Text(
                            if (isHardwareBacked) "Hardware Attested" else "Software Key",
                            style = MaterialTheme.typography.labelSmall,
                        )
                    }
                }
            }

            Text(
                buildString {
                    append(device.assignedIp)
                    if (device.enrolledAt.isNotBlank()) {
                        append(" • Enrolled: ${device.enrolledAt}")
                    }
                    if (!device.lastSeenAt.isNullOrBlank()) {
                        append(" • Last seen: ${device.lastSeenAt}")
                    }
                },
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )

            OutlinedButton(
                onClick = onRequestRevoke,
                enabled = !device.revoked && !isRevoking,
            ) {
                Text(if (device.revoked) "Revoked" else "Revoke")
            }
        }
    }
}

@Composable
private fun UsbOtgHardwareCard(
    devices: List<EnumeratedUsbDevice>,
    statusMessage: String?,
    onScan: () -> Unit,
    onRequestPermission: (EnumeratedUsbDevice) -> Unit,
    onOpenSerial: (EnumeratedUsbDevice) -> Unit,
) {
    Card(modifier = Modifier.fillMaxWidth()) {
        Column(modifier = Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Row(
                    modifier = Modifier.weight(1f),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Icon(Icons.Default.Usb, contentDescription = null)
                    Column {
                        Text("Connected USB OTG Hardware", style = MaterialTheme.typography.titleMedium)
                        if (statusMessage != null) {
                            Text(
                                statusMessage,
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        }
                    }
                }
                OutlinedButton(onClick = onScan) {
                    Icon(Icons.Default.Refresh, contentDescription = "Scan USB OTG", modifier = Modifier.size(18.dp))
                    Spacer(Modifier.width(6.dp))
                    Text("Scan USB")
                }
            }

            if (devices.isEmpty()) {
                Text(
                    "Connect a Milk-V Duo S, Raspberry Pi, PiKVM/NanoKVM gadget, or USB-UART adapter via OTG to inspect and grant access.",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            } else {
                devices.forEach { dev ->
                    val match = dev.match
                    val vidPid = match?.vidPidHex ?: "0x%04x:0x%04x".format(
                        dev.device.vendorId and 0xFFFF,
                        dev.device.productId and 0xFFFF,
                    )
                    Surface(
                        modifier = Modifier.fillMaxWidth(),
                        shape = RoundedCornerShape(8.dp),
                        color = MaterialTheme.colorScheme.surfaceVariant,
                    ) {
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(12.dp),
                            horizontalArrangement = Arrangement.SpaceBetween,
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Column(modifier = Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                                Text(
                                    match?.label ?: (dev.device.productName?.takeIf { it.isNotBlank() } ?: dev.deviceName),
                                    style = MaterialTheme.typography.bodyMedium,
                                )
                                Text(
                                    buildString {
                                        append(vidPid)
                                        if (match != null) {
                                            append(" • ${match.hardwareHint} (${match.kind.name})")
                                        } else {
                                            append(" • Unrecognized USB device")
                                        }
                                    },
                                    style = MaterialTheme.typography.bodySmall,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                )
                            }
                            if (dev.hasPermission) {
                                Row(
                                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                                    verticalAlignment = Alignment.CenterVertically,
                                ) {
                                    Surface(
                                        shape = RoundedCornerShape(12.dp),
                                        color = MaterialTheme.colorScheme.primaryContainer,
                                    ) {
                                        Text(
                                            "Permitted",
                                            style = MaterialTheme.typography.labelSmall,
                                            color = MaterialTheme.colorScheme.onPrimaryContainer,
                                            modifier = Modifier.padding(horizontal = 8.dp, vertical = 4.dp),
                                        )
                                    }
                                    OutlinedButton(onClick = { onOpenSerial(dev) }) {
                                        Text("Open Serial")
                                    }
                                }
                            } else {
                                OutlinedButton(onClick = { onRequestPermission(dev) }) {
                                    Text("Grant")
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun UsbSerialConsoleDialog(
    device: EnumeratedUsbDevice,
    controllerUrl: String,
    onDismiss: () -> Unit,
) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    val lineBuffer = remember(device.deviceName) { UsbSerialLineBuffer() }
    var baudRate by remember { mutableIntStateOf(UsbSerialSession.DEFAULT_BAUD_RATE) }
    var activeSession by remember { mutableStateOf<UsbSerialSession?>(null) }
    var serialStatus by remember { mutableStateOf("Opening USB serial session...") }
    var consoleOutput by remember { mutableStateOf("") }
    var commandInput by remember { mutableStateOf("") }
    var provisionControllerInput by remember(controllerUrl) { mutableStateOf(controllerUrl) }
    var provisionTokenInput by remember { mutableStateOf("") }

    LaunchedEffect(device.deviceName, baudRate) {
        val manager = context.getSystemService(Context.USB_SERVICE) as? UsbManager
        if (manager == null) {
            serialStatus = "USB host service unavailable"
            return@LaunchedEffect
        }
        val openResult = withContext(Dispatchers.IO) {
            UsbSerialSession.open(manager, device.device, baudRate)
        }
        openResult.fold(
            onSuccess = { session ->
                activeSession = session
                serialStatus = "Connected at $baudRate baud"
                try {
                    while (isActive) {
                        val chunk = withContext(Dispatchers.IO) {
                            session.readAvailable(maxBytes = 512, timeoutMs = 100)
                        }
                        if (chunk.isNotEmpty()) {
                            lineBuffer.appendBytes(chunk)
                            consoleOutput = lineBuffer.allText()
                        } else {
                            delay(25)
                        }
                    }
                } finally {
                    withContext(Dispatchers.IO) {
                        session.close()
                    }
                    if (activeSession === session) {
                        activeSession = null
                    }
                }
            },
            onFailure = { err ->
                serialStatus = "Serial open failed: ${err.message}"
            },
        )
    }

    AlertDialog(
        onDismissRequest = onDismiss,
        title = {
            Text(device.match?.label ?: device.deviceName)
        },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Text(
                    serialStatus,
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    listOf(115_200, 9_600).forEach { rate ->
                        FilterChip(
                            selected = baudRate == rate,
                            onClick = { baudRate = rate },
                            label = { Text("$rate") },
                        )
                    }
                }
                Surface(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(180.dp),
                    shape = RoundedCornerShape(8.dp),
                    color = MaterialTheme.colorScheme.surfaceVariant,
                ) {
                    Text(
                        text = consoleOutput.ifEmpty { "(waiting for serial output)" },
                        style = MaterialTheme.typography.bodySmall.copy(fontFamily = FontFamily.Monospace),
                        modifier = Modifier
                            .padding(8.dp)
                            .verticalScroll(rememberScrollState()),
                    )
                }
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    OutlinedTextField(
                        value = commandInput,
                        onValueChange = { commandInput = it },
                        label = { Text("Command") },
                        singleLine = true,
                        modifier = Modifier.weight(1f),
                    )
                    Button(
                        enabled = activeSession != null,
                        onClick = {
                            val session = activeSession ?: return@Button
                            val textToSend = commandInput
                            commandInput = ""
                            scope.launch {
                                val written = withContext(Dispatchers.IO) {
                                    session.writeLine(textToSend)
                                }
                                if (written >= 0) {
                                    lineBuffer.append("> $textToSend\n")
                                    consoleOutput = lineBuffer.allText()
                                } else {
                                    serialStatus = "Serial write failed ($written)"
                                }
                            }
                        },
                    ) {
                        Text("Send")
                    }
                }
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    OutlinedTextField(
                        value = provisionControllerInput,
                        onValueChange = { provisionControllerInput = it },
                        label = { Text("Controller URL") },
                        singleLine = true,
                        modifier = Modifier.weight(1f),
                    )
                    OutlinedTextField(
                        value = provisionTokenInput,
                        onValueChange = { provisionTokenInput = it },
                        label = { Text("Node Token") },
                        singleLine = true,
                        modifier = Modifier.weight(1f),
                    )
                }
                OutlinedButton(
                    enabled = activeSession != null,
                    onClick = {
                        val session = activeSession ?: return@OutlinedButton
                        val cmd = try {
                            buildUsbProvisioningCommand(
                                controllerUrl = provisionControllerInput,
                                nodeToken = provisionTokenInput,
                                targetKind = device.match?.kind ?: UsbTargetKind.KVM_APPLIANCE_GADGET,
                            )
                        } catch (e: IllegalArgumentException) {
                            serialStatus = e.message ?: "Invalid provisioning parameters"
                            return@OutlinedButton
                        }
                        scope.launch {
                            val written = withContext(Dispatchers.IO) {
                                session.writeLine(cmd)
                            }
                            if (written >= 0) {
                                lineBuffer.append("> $cmd\n")
                                consoleOutput = lineBuffer.allText()
                                serialStatus = "Sent USB bootstrap provisioning command"
                            } else {
                                serialStatus = "Serial provisioning write failed ($written)"
                            }
                        }
                    },
                    modifier = Modifier.fillMaxWidth(),
                ) {
                    Text("Provision")
                }
            }
        },
        confirmButton = {
            TextButton(onClick = onDismiss) {
                Text("Close")
            }
        },
        dismissButton = {
            TextButton(
                onClick = {
                    lineBuffer.clear()
                    consoleOutput = ""
                },
            ) {
                Text("Clear")
            }
        },
    )
}


@Composable
private fun SettingsScreen(
    tunnelStateLabel: String,
    onStartTunnel: () -> Unit,
    onStopTunnel: () -> Unit,
    controllerUrl: String,
    controllerPin: String,
    onSaveControllerConfig: (String, String) -> Unit,
    certVersion: Int,
    settingsStatus: String?,
    isRenewingCert: Boolean,
    onRenewCertificate: () -> Unit,
    onResetIdentity: () -> Unit,
    requireDeviceAuth: Boolean,
    onToggleRequireDeviceAuth: (Boolean) -> Unit,
) {
    val context = LocalContext.current
    val identity = remember(context) { KeystoreIdentityManager(context.applicationContext) }
    val certInfo = remember(certVersion, settingsStatus) {
        val cert = identity.loadMtlsCertificate()
        if (cert != null) {
            val decision = RenewalSchedule.evaluate(
                issuedAtEpochMs = cert.notBefore.time,
                expiresAtEpochMs = cert.notAfter.time,
            )
            Triple(decision, identity.getRecordedBackingTier(), cert)
        } else {
            null
        }
    }

    var urlInput by remember(controllerUrl) { mutableStateOf(controllerUrl) }
    var pinInput by remember(controllerPin) { mutableStateOf(controllerPin) }
    var showResetConfirm by remember { mutableStateOf(false) }

    LazyColumn(
        modifier = Modifier
            .fillMaxSize()
            .padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(16.dp),
    ) {
        if (!settingsStatus.isNullOrBlank()) {
            item {
                Surface(
                    modifier = Modifier.fillMaxWidth(),
                    shape = RoundedCornerShape(8.dp),
                    color = MaterialTheme.colorScheme.secondaryContainer,
                ) {
                    Text(
                        text = settingsStatus,
                        style = MaterialTheme.typography.bodyMedium,
                        color = MaterialTheme.colorScheme.onSecondaryContainer,
                        modifier = Modifier.padding(12.dp),
                    )
                }
            }
        }

        item {
            Card(modifier = Modifier.fillMaxWidth()) {
                Column(
                    modifier = Modifier.padding(16.dp),
                    verticalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text("WireGuard Mesh Tunnel", style = MaterialTheme.typography.titleMedium)
                        Surface(
                            shape = RoundedCornerShape(12.dp),
                            color = if (tunnelStateLabel.equals("UP", ignoreCase = true)) {
                                Color(0xFF1B5E20)
                            } else {
                                MaterialTheme.colorScheme.surfaceVariant
                            },
                        ) {
                            Text(
                                text = tunnelStateLabel,
                                style = MaterialTheme.typography.labelSmall,
                                color = if (tunnelStateLabel.equals("UP", ignoreCase = true)) {
                                    Color.White
                                } else {
                                    MaterialTheme.colorScheme.onSurfaceVariant
                                },
                                modifier = Modifier.padding(horizontal = 10.dp, vertical = 4.dp),
                            )
                        }
                    }
                    Text(
                        "Split-tunnel interface ozma0 routes mesh subnets while keeping regular internet traffic local.",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Column(modifier = Modifier.weight(1f)) {
                            Text(
                                "Require Device Auth for Tunnel",
                                style = MaterialTheme.typography.bodyMedium,
                            )
                            Text(
                                "Prompt for biometric or device credential before starting ozma0.",
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        }
                        Switch(
                            checked = requireDeviceAuth,
                            onCheckedChange = onToggleRequireDeviceAuth,
                        )
                    }
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        Button(onClick = onStartTunnel) {
                            Text("Start Tunnel")
                        }
                        OutlinedButton(onClick = onStopTunnel) {
                            Text("Stop Tunnel")
                        }
                    }
                }
            }
        }

        item {
            Card(modifier = Modifier.fillMaxWidth()) {
                Column(
                    modifier = Modifier.padding(16.dp),
                    verticalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    Text("mTLS Certificate Lifecycle", style = MaterialTheme.typography.titleMedium)
                    if (certInfo != null) {
                        val (decision, backingTier, certificate) = certInfo
                        val stateLabel = when (decision.state) {
                            CertLifecycleState.OK -> "Healthy"
                            CertLifecycleState.RENEW_RECOMMENDED -> "Renewal Recommended (Day 15+)"
                            CertLifecycleState.EXPIRY_WARNING_7D -> "Expiring Soon (<= 7 days)"
                            CertLifecycleState.EXPIRY_PERSISTENT_3D -> "Critical Expiry (<= 3 days)"
                            CertLifecycleState.EXPIRED_DEGRADED -> "Expired (Degraded)"
                        }
                        Text(
                            text = "${decision.remainingDays} day(s) remaining • $stateLabel",
                            style = MaterialTheme.typography.bodyMedium,
                        )
                        Text(
                            text = "Key backing tier: ${backingTier.wireValue}",
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                        val serial = identity.getRecordedCertificateSerial()
                            ?: certificate.serialNumber.toString(16)
                        val expiresAt = identity.getRecordedCertificateExpiryEpochMs()
                            ?: certificate.notAfter.time
                        Text(
                            text = "Serial: $serial • Expires: " +
                                java.text.DateFormat.getDateTimeInstance()
                                    .format(java.util.Date(expiresAt)),
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    } else {
                        Text(
                            text = "No enrolled mTLS certificate present on this device.",
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }

                    Row(
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Button(
                            onClick = onRenewCertificate,
                            enabled = certInfo != null && !isRenewingCert,
                        ) {
                            if (isRenewingCert) {
                                CircularProgressIndicator(
                                    modifier = Modifier.size(16.dp),
                                    strokeWidth = 2.dp,
                                )
                                Spacer(Modifier.width(8.dp))
                            }
                            Text("Renew Certificate Now")
                        }
                        OutlinedButton(onClick = { showResetConfirm = true }) {
                            Text("Reset Local Identity")
                        }
                    }
                }
            }
        }

        item {
            Card(modifier = Modifier.fillMaxWidth()) {
                Column(
                    modifier = Modifier.padding(16.dp),
                    verticalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    Text("Controller Endpoint & Pinning", style = MaterialTheme.typography.titleMedium)
                    OutlinedTextField(
                        value = urlInput,
                        onValueChange = { urlInput = it },
                        label = { Text("Controller URL") },
                        placeholder = { Text("https://controller.ozma.local:8443") },
                        singleLine = true,
                        modifier = Modifier.fillMaxWidth(),
                    )
                    OutlinedTextField(
                        value = pinInput,
                        onValueChange = { pinInput = it },
                        label = { Text("Controller SHA-256 Fingerprint") },
                        placeholder = { Text("64-hex SHA-256 pin") },
                        singleLine = true,
                        modifier = Modifier.fillMaxWidth(),
                    )
                    Button(
                        onClick = { onSaveControllerConfig(urlInput.trim(), pinInput.trim()) },
                        enabled = urlInput.isNotBlank(),
                    ) {
                        Text("Save Controller Config")
                    }
                }
            }
        }
    }

    if (showResetConfirm) {
        AlertDialog(
            onDismissRequest = { showResetConfirm = false },
            title = { Text("Reset Local Identity?") },
            text = {
                Text(
                    "This removes the device's mTLS certificate, AndroidKeyStore keys, WireGuard configuration, and saved controller settings. You will need to re-enroll via QR code.",
                )
            },
            confirmButton = {
                Button(
                    onClick = {
                        showResetConfirm = false
                        onResetIdentity()
                    },
                ) {
                    Text("Reset")
                }
            },
            dismissButton = {
                TextButton(onClick = { showResetConfirm = false }) {
                    Text("Cancel")
                }
            },
        )
    }
}
