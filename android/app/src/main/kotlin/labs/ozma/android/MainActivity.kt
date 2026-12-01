package labs.ozma.android

import android.content.Intent
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.lifecycle.lifecycleScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import labs.ozma.android.crypto.KeystoreIdentityManager
import labs.ozma.android.ffi.OzmaNative
import labs.ozma.android.integrity.IntegrityProvider
import labs.ozma.android.network.EnrollmentRequest
import labs.ozma.android.network.MobileEnrollmentClient
import labs.ozma.android.ui.OzmaApp
import labs.ozma.android.workers.RenewalSchedule

class MainActivity : ComponentActivity() {

    private var deepLinkEnrollUri by mutableStateOf<String?>(null)

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        deepLinkEnrollUri = extractEnrollUri(intent)
        RenewalSchedule.schedulePeriodic(this)

        setContent {
            OzmaApp(
                initialEnrollUri = deepLinkEnrollUri,
                onEnrollRequested = { rawUri -> performEnrollment(rawUri) },
            )
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        extractEnrollUri(intent)?.let { deepLinkEnrollUri = it }
    }

    private fun extractEnrollUri(intent: Intent?): String? {
        val data = intent?.data ?: return null
        return if (data.scheme == "ozma-enroll") data.toString() else null
    }

    private fun performEnrollment(rawUri: String) {
        val parsed = OzmaNative.parseEnrollmentUriSafe(rawUri).getOrNull() ?: return
        lifecycleScope.launch(Dispatchers.IO) {
            val identity = KeystoreIdentityManager(applicationContext)
            val challenge = identity.generateRandomChallenge()
            val mtls = identity.generateMtlsKeypair(challenge)
            val wg = identity.getOrCreateWireGuardKeypair()
            val verdict = IntegrityProvider.requestIntegrityVerdict(
                context = applicationContext,
                nonceBase64 = parsed.token,
            )

            val client = MobileEnrollmentClient(
                baseUrl = "https://${parsed.endpoint}",
                pinnedControllerSha256 = parsed.controllerFingerprint,
            )
            client.enroll(
                EnrollmentRequest(
                    token = parsed.token,
                    mtlsPublicKeyDerBase64 = mtls.publicKeyDerBase64,
                    wireguardPublicKeyBase64 = wg.publicKeyBase64,
                    keyAttestationChainBase64 = mtls.attestationChainBase64,
                    keyBackingTier = mtls.backingTier,
                    integrityProvider = verdict.provider,
                    integrityToken = verdict.token,
                ),
            ).onSuccess { resp ->
                identity.storeSignedMtlsCertificatePem(resp.clientCertificatePem)
            }
        }
    }
}
