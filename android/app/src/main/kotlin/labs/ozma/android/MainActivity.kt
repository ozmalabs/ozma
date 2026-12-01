package labs.ozma.android

import android.app.Activity
import android.content.Context
import android.content.Intent
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.lifecycle.lifecycleScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import labs.ozma.android.crypto.KeystoreIdentityManager
import labs.ozma.android.ffi.OzmaNative
import labs.ozma.android.integrity.IntegrityProvider
import labs.ozma.android.network.ControllerFleetClient
import labs.ozma.android.network.EnrollmentRequest
import labs.ozma.android.network.MobileEnrollmentClient
import labs.ozma.android.onboarding.QrAndNfcOnboarding
import labs.ozma.android.ui.OzmaApp
import labs.ozma.android.ui.OzmaDestination
import labs.ozma.android.vpn.OzmaVpnManager
import labs.ozma.android.vpn.WireGuardTunnelConfig
import labs.ozma.android.workers.ApprovalPollWorker
import labs.ozma.android.workers.RenewalSchedule

class MainActivity : ComponentActivity() {

    companion object {
        private const val CONTROLLER_PREFS_NAME = "ozma_controller_prefs"
        private const val KEY_CONTROLLER_URL = "controller_url"
        private const val KEY_CONTROLLER_PIN = "controller_pin"
    }

    private var deepLinkEnrollUri by mutableStateOf<String?>(null)
    private var requestedTab by mutableStateOf<OzmaDestination?>(null)
    private var fleetClient by mutableStateOf<ControllerFleetClient?>(null)
    private var mobileClient by mutableStateOf<MobileEnrollmentClient?>(null)
    private var enrollmentStatus by mutableStateOf<String?>(null)
    private var isEnrolling by mutableStateOf(false)

    private lateinit var vpnManager: OzmaVpnManager
    private var pendingTunnelConfig: WireGuardTunnelConfig? = null

    private val vpnConsentLauncher = registerForActivityResult(
        ActivityResultContracts.StartActivityForResult(),
    ) { result ->
        val cfg = pendingTunnelConfig
        pendingTunnelConfig = null
        if (result.resultCode == Activity.RESULT_OK && cfg != null) {
            lifecycleScope.launch(Dispatchers.IO) {
                runCatching { vpnManager.startTunnel(cfg) }
                    .onSuccess { state ->
                        withContext(Dispatchers.Main) {
                            enrollmentStatus = "Enrolled and WireGuard tunnel $state"
                        }
                    }
                    .onFailure { err ->
                        withContext(Dispatchers.Main) {
                            enrollmentStatus = "Enrolled, but tunnel start failed: ${err.message}"
                        }
                    }
            }
        } else if (cfg != null) {
            enrollmentStatus = "Enrolled, but VPN consent was declined"
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        vpnManager = OzmaVpnManager(applicationContext)

        handleIncomingIntent(intent)
        restoreClientsFromPrefs()

        RenewalSchedule.schedulePeriodic(this)
        val prefs = getSharedPreferences(CONTROLLER_PREFS_NAME, Context.MODE_PRIVATE)
        ApprovalPollWorker.schedulePeriodic(
            context = this,
            controllerUrl = prefs.getString(KEY_CONTROLLER_URL, null),
            controllerPin = prefs.getString(KEY_CONTROLLER_PIN, null),
        )

        setContent {
            OzmaApp(
                initialEnrollUri = deepLinkEnrollUri,
                initialTab = requestedTab,
                onEnrollRequested = { rawUri -> performEnrollment(rawUri) },
                fleetClient = fleetClient,
                mobileClient = mobileClient,
                enrollmentStatus = enrollmentStatus,
                isEnrolling = isEnrolling,
            )
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        handleIncomingIntent(intent)
    }

    private fun handleIncomingIntent(intent: Intent?) {
        val nfcPayload = QrAndNfcOnboarding.extractPayloadFromNfcIntent(intent)
        if (!nfcPayload.isNullOrBlank()) {
            deepLinkEnrollUri = nfcPayload
            requestedTab = OzmaDestination.ENROLL
            return
        }

        val data = intent?.data
        if (data != null && (data.scheme == "ozma-enroll" || data.scheme == "ozma-node-enroll")) {
            deepLinkEnrollUri = data.toString()
            requestedTab = OzmaDestination.ENROLL
            return
        }

        if (intent?.getStringExtra(ApprovalPollWorker.EXTRA_OPEN_TAB) == ApprovalPollWorker.TAB_APPROVALS) {
            requestedTab = OzmaDestination.APPROVALS
        }
    }

    private fun restoreClientsFromPrefs() {
        val prefs = getSharedPreferences(CONTROLLER_PREFS_NAME, Context.MODE_PRIVATE)
        val baseUrl = prefs.getString(KEY_CONTROLLER_URL, null)?.takeIf { it.isNotBlank() } ?: return
        val pin = prefs.getString(KEY_CONTROLLER_PIN, null)?.takeIf { it.isNotBlank() }
        val identity = KeystoreIdentityManager(applicationContext)
        if (identity.loadMtlsCertificate() == null || identity.loadMtlsPrivateKey() == null) {
            return
        }
        initializeLiveClients(baseUrl, pin, identity)
    }

    private fun initializeLiveClients(
        baseUrl: String,
        pin: String?,
        identity: KeystoreIdentityManager,
    ) {
        val keyProvider: () -> Pair<java.security.PrivateKey, java.security.cert.X509Certificate>? = {
            val key = identity.loadMtlsPrivateKey()
            val cert = identity.loadMtlsCertificate()
            if (key != null && cert != null) key to cert else null
        }
        fleetClient = ControllerFleetClient(
            baseUrl = baseUrl,
            pinnedControllerSha256 = pin,
            clientKeyProvider = keyProvider,
        )
        mobileClient = MobileEnrollmentClient(
            baseUrl = baseUrl,
            pinnedControllerSha256 = pin,
            clientKeyProvider = keyProvider,
        )
    }

    private fun performEnrollment(rawUri: String) {
        val parsed = OzmaNative.parseEnrollmentUriSafe(rawUri).getOrElse { err ->
            enrollmentStatus = "Invalid enrollment URI: ${err.message}"
            return
        }
        isEnrolling = true
        enrollmentStatus = "Provisioning hardware-backed keys..."

        lifecycleScope.launch(Dispatchers.IO) {
            try {
                val identity = KeystoreIdentityManager(applicationContext)
                val challenge = identity.generateRandomChallenge()
                val mtls = identity.generateMtlsKeypair(challenge)
                val wg = identity.getOrCreateWireGuardKeypair()
                val verdict = IntegrityProvider.requestIntegrityVerdict(
                    context = applicationContext,
                    nonceBase64 = parsed.token,
                )

                val baseUrl = "https://${parsed.endpoint}"
                val enrollClient = MobileEnrollmentClient(
                    baseUrl = baseUrl,
                    pinnedControllerSha256 = parsed.controllerFingerprint,
                )
                val enrollResult = enrollClient.enroll(
                    EnrollmentRequest(
                        token = parsed.token,
                        mtlsPublicKeyDerBase64 = mtls.publicKeyDerBase64,
                        wireguardPublicKeyBase64 = wg.publicKeyBase64,
                        keyAttestationChainBase64 = mtls.attestationChainBase64,
                        keyBackingTier = mtls.backingTier,
                        integrityProvider = verdict.provider,
                        integrityToken = verdict.token,
                    ),
                )

                enrollResult.fold(
                    onSuccess = { resp ->
                        identity.storeSignedMtlsCertificatePem(resp.clientCertificatePem)
                        getSharedPreferences(CONTROLLER_PREFS_NAME, Context.MODE_PRIVATE)
                            .edit()
                            .putString(KEY_CONTROLLER_URL, baseUrl)
                            .putString(KEY_CONTROLLER_PIN, parsed.controllerFingerprint)
                            .apply()

                        ApprovalPollWorker.schedulePeriodic(
                            context = applicationContext,
                            controllerUrl = baseUrl,
                            controllerPin = parsed.controllerFingerprint,
                        )

                        val wgPrivateKey = identity.decryptWireGuardPrivateKeyBase64()
                        val wgConfig = if (wgPrivateKey != null) {
                            WireGuardTunnelConfig(
                                assignedAddressCidr = resp.assignedIpCidr,
                                privateKeyBase64 = wgPrivateKey,
                                controllerPublicKeyBase64 = resp.controllerWgPublicKey,
                                controllerEndpoint = resp.controllerWgEndpoint,
                                allowedIps = resp.allowedIps,
                            )
                        } else {
                            null
                        }

                        withContext(Dispatchers.Main) {
                            initializeLiveClients(baseUrl, parsed.controllerFingerprint, identity)
                            if (wgConfig != null) {
                                val prepareIntent = vpnManager.prepareVpnIntent()
                                if (prepareIntent != null) {
                                    pendingTunnelConfig = wgConfig
                                    enrollmentStatus = "Enrolled (${resp.assignedIpCidr}); requesting VPN consent..."
                                    vpnConsentLauncher.launch(prepareIntent)
                                } else {
                                    withContext(Dispatchers.IO) {
                                        runCatching { vpnManager.startTunnel(wgConfig) }
                                    }.onSuccess { state ->
                                        enrollmentStatus = "Enrolled (${resp.assignedIpCidr}); WireGuard tunnel $state"
                                    }.onFailure { err ->
                                        enrollmentStatus = "Enrolled (${resp.assignedIpCidr}); tunnel error: ${err.message}"
                                    }
                                }
                            } else {
                                enrollmentStatus = "Enrolled (${resp.assignedIpCidr})"
                            }
                        }
                    },
                    onFailure = { err ->
                        withContext(Dispatchers.Main) {
                            enrollmentStatus = "Enrollment failed: ${err.message}"
                        }
                    },
                )
            } finally {
                withContext(Dispatchers.Main) {
                    isEnrolling = false
                }
            }
        }
    }
}
