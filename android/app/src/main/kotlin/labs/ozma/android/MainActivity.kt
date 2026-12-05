package labs.ozma.android

import android.app.Activity
import android.content.Context
import android.content.Intent
import android.os.Bundle
import androidx.activity.compose.setContent
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.fragment.app.FragmentActivity
import androidx.lifecycle.lifecycleScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import labs.ozma.android.crypto.DeviceAuthGate
import labs.ozma.android.crypto.KeystoreIdentityManager
import labs.ozma.android.crypto.MobileCertificateRenewal
import labs.ozma.android.ffi.OzmaNative
import labs.ozma.android.integrity.IntegrityProvider
import labs.ozma.android.network.ControllerFleetClient
import labs.ozma.android.network.EnrollmentRequest
import labs.ozma.android.network.MobileApiException
import labs.ozma.android.network.MobileEnrollmentClient
import labs.ozma.android.onboarding.QrAndNfcOnboarding
import labs.ozma.android.ui.OzmaApp
import labs.ozma.android.ui.OzmaDestination
import labs.ozma.android.vpn.OzmaVpnManager
import labs.ozma.android.vpn.WireGuardTunnelConfig
import labs.ozma.android.workers.ApprovalPollWorker
import labs.ozma.android.workers.RenewalSchedule
import java.text.DateFormat
import java.util.Date

class MainActivity : FragmentActivity() {

    companion object {
        private const val CONTROLLER_PREFS_NAME = "ozma_controller_prefs"
        private const val KEY_CONTROLLER_URL = "controller_url"
        private const val KEY_CONTROLLER_PIN = "controller_pin"
        private const val KEY_WG_ASSIGNED_CIDR = "wg_assigned_cidr"
        private const val KEY_WG_CTRL_PUBKEY = "wg_ctrl_pubkey"
        private const val KEY_WG_CTRL_ENDPOINT = "wg_ctrl_endpoint"
        private const val KEY_WG_ALLOWED_IPS = "wg_allowed_ips"
        private const val KEY_REQUIRE_DEVICE_AUTH = "require_device_auth"
    }

    private var deepLinkEnrollUri by mutableStateOf<String?>(null)
    private var requestedTab by mutableStateOf<OzmaDestination?>(null)
    private var fleetClient by mutableStateOf<ControllerFleetClient?>(null)
    private var mobileClient by mutableStateOf<MobileEnrollmentClient?>(null)
    private var enrollmentStatus by mutableStateOf<String?>(null)
    private var isEnrolling by mutableStateOf(false)
    private var tunnelStateLabel by mutableStateOf("DOWN")
    private var controllerUrlState by mutableStateOf("")
    private var controllerPinState by mutableStateOf("")
    private var certVersion by mutableIntStateOf(0)
    private var settingsStatus by mutableStateOf<String?>(null)
    private var isRenewingCert by mutableStateOf(false)
    private var requireDeviceAuthState by mutableStateOf(false)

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
                            tunnelStateLabel = state.name
                            enrollmentStatus = "Enrolled and WireGuard tunnel $state"
                            settingsStatus = "WireGuard tunnel $state"
                        }
                    }
                    .onFailure { err ->
                        withContext(Dispatchers.Main) {
                            enrollmentStatus = "Enrolled, but tunnel start failed: ${err.message}"
                            settingsStatus = "Tunnel start failed: ${err.message}"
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
        runCatching { vpnManager.refreshState().name }.onSuccess { tunnelStateLabel = it }

        RenewalSchedule.schedulePeriodic(this)
        val prefs = getSharedPreferences(CONTROLLER_PREFS_NAME, Context.MODE_PRIVATE)
        controllerUrlState = prefs.getString(KEY_CONTROLLER_URL, "") ?: ""
        controllerPinState = prefs.getString(KEY_CONTROLLER_PIN, "") ?: ""
        requireDeviceAuthState = prefs.getBoolean(KEY_REQUIRE_DEVICE_AUTH, false)
        ApprovalPollWorker.schedulePeriodic(
            context = this,
            controllerUrl = controllerUrlState.takeIf { it.isNotBlank() },
            controllerPin = controllerPinState.takeIf { it.isNotBlank() },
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
                tunnelStateLabel = tunnelStateLabel,
                onStartTunnel = { startManualTunnel() },
                onStopTunnel = { stopManualTunnel() },
                controllerUrl = controllerUrlState,
                controllerPin = controllerPinState,
                onSaveControllerConfig = { url, pin -> saveControllerConfig(url, pin) },
                certVersion = certVersion,
                settingsStatus = settingsStatus,
                isRenewingCert = isRenewingCert,
                onRenewCertificate = { renewCertificateNow() },
                onResetIdentity = { resetLocalIdentity() },
                requireDeviceAuth = requireDeviceAuthState,
                onToggleRequireDeviceAuth = { enabled -> setRequireDeviceAuth(enabled) },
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
                        identity.storeSignedMtlsCertificatePem(
                            certPem = resp.clientCertificatePem,
                            caCertPem = resp.caCertificatePem,
                            certSerial = resp.certSerial,
                            expiresAtEpochMs = resp.expiresAtEpochMs,
                        )
                        getSharedPreferences(CONTROLLER_PREFS_NAME, Context.MODE_PRIVATE)
                            .edit()
                            .putString(KEY_CONTROLLER_URL, baseUrl)
                            .putString(KEY_CONTROLLER_PIN, parsed.controllerFingerprint)
                            .putString(KEY_WG_ASSIGNED_CIDR, resp.assignedIpCidr)
                            .putString(KEY_WG_CTRL_PUBKEY, resp.controllerWgPublicKey)
                            .putString(KEY_WG_CTRL_ENDPOINT, resp.controllerWgEndpoint)
                            .putString(KEY_WG_ALLOWED_IPS, resp.allowedIps.joinToString(","))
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
                            controllerUrlState = baseUrl
                            controllerPinState = parsed.controllerFingerprint
                            certVersion++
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
                                        tunnelStateLabel = state.name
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
            } catch (err: Exception) {
                withContext(Dispatchers.Main) {
                    enrollmentStatus = "Enrollment failed: ${err.message}"
                }
            } finally {
                withContext(Dispatchers.Main) {
                    isEnrolling = false
                }
            }
        }
    }

    private fun loadSavedTunnelConfig(): WireGuardTunnelConfig? {
        val prefs = getSharedPreferences(CONTROLLER_PREFS_NAME, Context.MODE_PRIVATE)
        val cidr = prefs.getString(KEY_WG_ASSIGNED_CIDR, null)?.takeIf { it.isNotBlank() } ?: return null
        val ctrlPub = prefs.getString(KEY_WG_CTRL_PUBKEY, null)?.takeIf { it.isNotBlank() } ?: return null
        val ctrlEndpoint = prefs.getString(KEY_WG_CTRL_ENDPOINT, null)?.takeIf { it.isNotBlank() } ?: return null
        val allowedRaw = prefs.getString(KEY_WG_ALLOWED_IPS, null).orEmpty()
        val allowedIps = allowedRaw.split(",").map { it.trim() }.filter { it.isNotEmpty() }
            .ifEmpty { WireGuardTunnelConfig.DEFAULT_MESH_ALLOWED_IPS }
        val privKey = KeystoreIdentityManager(applicationContext).decryptWireGuardPrivateKeyBase64() ?: return null
        return WireGuardTunnelConfig(
            assignedAddressCidr = cidr,
            privateKeyBase64 = privKey,
            controllerPublicKeyBase64 = ctrlPub,
            controllerEndpoint = ctrlEndpoint,
            allowedIps = allowedIps,
        )
    }

    private fun startManualTunnel() {
        DeviceAuthGate.authenticateIfConfigured(
            activity = this,
            title = "Unlock Ozma Tunnel",
            subtitle = "Authenticate to start the WireGuard mesh tunnel",
            requireDeviceAuth = requireDeviceAuthState,
            onSuccess = { launchManualTunnelStart() },
            onError = { err -> settingsStatus = "Tunnel authentication failed: $err" },
        )
    }

    private fun launchManualTunnelStart() {
        lifecycleScope.launch(Dispatchers.IO) {
            val cfg = loadSavedTunnelConfig()
            if (cfg == null) {
                withContext(Dispatchers.Main) {
                    settingsStatus = "No WireGuard configuration saved. Enroll device first."
                }
                return@launch
            }
            withContext(Dispatchers.Main) {
                val prepareIntent = vpnManager.prepareVpnIntent()
                if (prepareIntent != null) {
                    pendingTunnelConfig = cfg
                    settingsStatus = "Requesting VPN consent..."
                    vpnConsentLauncher.launch(prepareIntent)
                } else {
                    lifecycleScope.launch(Dispatchers.IO) {
                        runCatching { vpnManager.startTunnel(cfg) }
                            .onSuccess { state ->
                                withContext(Dispatchers.Main) {
                                    tunnelStateLabel = state.name
                                    settingsStatus = "WireGuard tunnel $state"
                                }
                            }
                            .onFailure { err ->
                                withContext(Dispatchers.Main) {
                                    settingsStatus = "Failed to start tunnel: ${err.message}"
                                }
                            }
                    }
                }
            }
        }
    }

    private fun stopManualTunnel() {
        lifecycleScope.launch(Dispatchers.IO) {
            runCatching { vpnManager.stopTunnel() }
                .onSuccess { state ->
                    withContext(Dispatchers.Main) {
                        tunnelStateLabel = state.name
                        settingsStatus = "WireGuard tunnel $state"
                    }
                }
                .onFailure { err ->
                    withContext(Dispatchers.Main) {
                        settingsStatus = "Failed to stop tunnel: ${err.message}"
                    }
                }
        }
    }

    private fun renewCertificateNow() {
        if (isRenewingCert) return
        val baseUrl = controllerUrlState.trim()
        if (baseUrl.isBlank()) {
            settingsStatus = "Configure Controller URL before renewing certificate."
            return
        }
        isRenewingCert = true
        settingsStatus = "Renewing mTLS certificate..."
        lifecycleScope.launch(Dispatchers.IO) {
            try {
                val identity = KeystoreIdentityManager(applicationContext)
                val cert = identity.loadMtlsCertificate()
                val privateKey = identity.loadMtlsPrivateKey()
                if (cert == null || privateKey == null) {
                    withContext(Dispatchers.Main) {
                        settingsStatus = "No enrolled mTLS keypair found."
                    }
                    return@launch
                }

                val pin = controllerPinState.trim().takeIf { it.isNotBlank() }
                val client = MobileEnrollmentClient(
                    baseUrl = baseUrl,
                    pinnedControllerSha256 = pin,
                    clientKeyProvider = { privateKey to cert },
                )
                val result = MobileCertificateRenewal.renew(identity, client)
                withContext(Dispatchers.Main) {
                    result.fold(
                        onSuccess = { response ->
                            certVersion++
                            initializeLiveClients(baseUrl, pin, identity)
                            settingsStatus =
                                "mTLS certificate renewed (serial ${response.certSerial}, " +
                                    "expires ${DateFormat.getDateTimeInstance().format(Date(response.expiresAtEpochMs))})."
                        },
                        onFailure = { err ->
                            settingsStatus = if (err is MobileApiException && err.isRenewalProofRejection) {
                                "Certificate renewal rejected (${err.code}): ${err.detailMessage}"
                            } else {
                                "Certificate renewal failed: ${err.message}"
                            }
                        },
                    )
                }
            } finally {
                withContext(Dispatchers.Main) {
                    isRenewingCert = false
                }
            }
        }
    }

    private fun resetLocalIdentity() {
        lifecycleScope.launch(Dispatchers.IO) {
            runCatching { vpnManager.stopTunnel() }
            KeystoreIdentityManager(applicationContext).resetIdentity()
            getSharedPreferences(CONTROLLER_PREFS_NAME, Context.MODE_PRIVATE).edit().clear().apply()
            withContext(Dispatchers.Main) {
                fleetClient = null
                mobileClient = null
                tunnelStateLabel = "DOWN"
                controllerUrlState = ""
                controllerPinState = ""
                requireDeviceAuthState = false
                certVersion++
                settingsStatus = "Local identity and WireGuard configuration cleared."
            }
        }
    }

    private fun setRequireDeviceAuth(enabled: Boolean) {
        getSharedPreferences(CONTROLLER_PREFS_NAME, Context.MODE_PRIVATE)
            .edit()
            .putBoolean(KEY_REQUIRE_DEVICE_AUTH, enabled)
            .apply()
        requireDeviceAuthState = enabled
        settingsStatus = if (enabled) {
            "Device authentication required before starting WireGuard tunnel."
        } else {
            "Device authentication requirement disabled for tunnel start."
        }
    }

    private fun saveControllerConfig(url: String, pin: String) {
        val cleanUrl = url.trim()
        val cleanPin = pin.trim()
        getSharedPreferences(CONTROLLER_PREFS_NAME, Context.MODE_PRIVATE)
            .edit()
            .putString(KEY_CONTROLLER_URL, cleanUrl)
            .putString(KEY_CONTROLLER_PIN, cleanPin)
            .apply()
        controllerUrlState = cleanUrl
        controllerPinState = cleanPin

        val identity = KeystoreIdentityManager(applicationContext)
        if (cleanUrl.isNotBlank() && identity.loadMtlsCertificate() != null && identity.loadMtlsPrivateKey() != null) {
            initializeLiveClients(cleanUrl, cleanPin.takeIf { it.isNotBlank() }, identity)
        }
        ApprovalPollWorker.schedulePeriodic(
            context = applicationContext,
            controllerUrl = cleanUrl.takeIf { it.isNotBlank() },
            controllerPin = cleanPin.takeIf { it.isNotBlank() },
        )
        settingsStatus = "Controller endpoint and pin saved."
    }
}
