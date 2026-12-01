package labs.ozma.android.ui

import android.view.SurfaceHolder
import android.view.SurfaceView
import androidx.compose.foundation.background
import androidx.compose.foundation.border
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
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.CheckCircle
import androidx.compose.material.icons.filled.Computer
import androidx.compose.material.icons.filled.Devices
import androidx.compose.material.icons.filled.Monitor
import androidx.compose.material.icons.filled.QrCodeScanner
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilterChip
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.NavigationBar
import androidx.compose.material3.NavigationBarItem
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import labs.ozma.android.ffi.DisplayNodeData
import labs.ozma.android.ffi.OzmaNative
import labs.ozma.android.input.HidKeyCodes
import labs.ozma.android.input.KvmInputController
import labs.ozma.android.input.PointerMode
import labs.ozma.android.input.StickyModifierBits

enum class OzmaDestination(val label: String, val icon: ImageVector) {
    FLEET("Fleet", Icons.Default.Computer),
    KVM("KVM Console", Icons.Default.Monitor),
    APPROVALS("Approvals", Icons.Default.CheckCircle),
    ENROLL("Enroll QR", Icons.Default.QrCodeScanner),
    DEVICES("Devices", Icons.Default.Devices),
}

data class FleetNodeUi(
    val id: String,
    val name: String,
    val meshIp: String,
    val target: String,
    val online: Boolean,
)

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

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun OzmaApp(
    initialEnrollUri: String? = null,
    onEnrollRequested: (String) -> Unit = {},
) {
    var selectedTab by remember {
        mutableStateOf(if (initialEnrollUri != null) OzmaDestination.ENROLL else OzmaDestination.FLEET)
    }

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
                    OzmaDestination.FLEET -> FleetScreen(onOpenKvm = { selectedTab = OzmaDestination.KVM })
                    OzmaDestination.KVM -> KvmConsoleScreen()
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
private fun FleetScreen(onOpenKvm: () -> Unit) {
    val sampleNodes = remember {
        listOf(
            FleetNodeUi("node-1", "lab-workstation-01", "10.200.0.10", "PiKVM / x86_64", true),
            FleetNodeUi("node-2", "rack-duo-s", "10.200.0.14", "Milk-V Duo S", true),
            FleetNodeUi("node-3", "edge-nanokvm", "10.200.0.21", "NanoKVM", false),
        )
    }

    LazyColumn(
        modifier = Modifier
            .fillMaxSize()
            .padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        items(sampleNodes, key = { it.id }) { node ->
            Card(modifier = Modifier.fillMaxWidth()) {
                Column(modifier = Modifier.padding(16.dp)) {
                    Text(node.name, style = MaterialTheme.typography.titleMedium)
                    Text(
                        "${node.meshIp} • ${node.target} • ${if (node.online) "Online" else "Offline"}",
                        style = MaterialTheme.typography.bodySmall,
                    )
                    Spacer(Modifier.height(8.dp))
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        Button(onClick = onOpenKvm, enabled = node.online) {
                            Text("Open KVM")
                        }
                        OutlinedButton(onClick = { /* controller power_on / reset RPC */ }) {
                            Text("Reset")
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun KvmConsoleScreen() {
    val inputController = remember { KvmInputController() }
    var pointerMode by remember { mutableStateOf(PointerMode.DIRECT_TOUCH) }
    var modifierMask by remember { mutableIntStateOf(0) }
    var lastMacroStatus by remember { mutableStateOf("Ready") }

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

    val displayProjection = remember(sampleSceneJson) {
        OzmaNative.projectDisplayIrSafe(sampleSceneJson).getOrNull()
    }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .padding(12.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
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
        }

        Box(
            modifier = Modifier
                .fillMaxWidth()
                .height(210.dp)
                .background(Color.Black)
                .border(1.dp, MaterialTheme.colorScheme.outline),
            contentAlignment = Alignment.Center,
        ) {
            AndroidView(
                factory = { ctx ->
                    SurfaceView(ctx).apply {
                        holder.addCallback(
                            object : SurfaceHolder.Callback {
                                override fun surfaceCreated(holder: SurfaceHolder) {}
                                override fun surfaceChanged(
                                    holder: SurfaceHolder,
                                    format: Int,
                                    width: Int,
                                    height: Int,
                                ) {}
                                override fun surfaceDestroyed(holder: SurfaceHolder) {}
                            },
                        )
                    }
                },
                modifier = Modifier.fillMaxSize(),
            )
            Text("H.264/H.265 Surface • $lastMacroStatus", color = Color.White)
        }

        // Sticky modifiers & BIOS macro toolbar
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
                val ev = inputController.buildKeyTap(HidKeyCodes.ESCAPE)
                modifierMask = inputController.stickyModifiers
                lastMacroStatus = "Sent Esc (${ev.size} events)"
            }) { Text("Esc") }

            OutlinedButton(onClick = {
                val ev = inputController.buildKeyTap(HidKeyCodes.TAB)
                modifierMask = inputController.stickyModifiers
                lastMacroStatus = "Sent Tab (${ev.size} events)"
            }) { Text("Tab") }

            OutlinedButton(onClick = {
                val ev = inputController.buildCtrlAltDel()
                lastMacroStatus = "Sent Ctrl+Alt+Del (${ev.size} events)"
            }) { Text("Ctrl+Alt+Del") }

            OutlinedButton(onClick = {
                val ev = inputController.buildEnterBios()
                lastMacroStatus = "Sent Enter BIOS / F2 (${ev.size} events)"
            }) { Text("Enter BIOS") }
        }

        Text("Display IR Native Cards", style = MaterialTheme.typography.titleSmall)
        DisplayIrCardList(nodes = displayProjection?.nodes.orEmpty())
    }
}

@Composable
private fun DisplayIrCardList(nodes: List<DisplayNodeData>) {
    LazyColumn(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        items(nodes, key = { it.id }) { node ->
            Card(modifier = Modifier.fillMaxWidth()) {
                Column(modifier = Modifier.padding(12.dp)) {
                    Text(
                        "${node.role.uppercase()} • ${node.label ?: node.id}",
                        style = MaterialTheme.typography.labelLarge,
                    )
                    if (!node.value.isNullOrBlank()) {
                        Text(node.value, style = MaterialTheme.typography.bodyMedium)
                    }
                    Text(
                        "bounds=(${node.x}, ${node.y}, ${node.width}x${node.height}) interactive=${node.interactive}",
                        style = MaterialTheme.typography.bodySmall,
                    )
                }
            }
        }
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
