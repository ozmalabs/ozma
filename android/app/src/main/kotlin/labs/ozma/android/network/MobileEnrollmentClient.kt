package labs.ozma.android.network

import android.os.Build
import labs.ozma.android.crypto.KeyBackingTier
import labs.ozma.android.vpn.WireGuardTunnelConfig
import okhttp3.ConnectionPool
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import org.json.JSONArray
import org.json.JSONObject
import java.io.ByteArrayInputStream
import java.net.Socket
import java.security.KeyStore
import java.security.MessageDigest
import java.security.Principal
import java.security.PrivateKey
import java.security.SecureRandom
import java.security.cert.CertificateFactory
import java.security.cert.X509Certificate
import java.util.concurrent.TimeUnit
import javax.net.ssl.SSLContext
import javax.net.ssl.TrustManagerFactory
import javax.net.ssl.X509ExtendedKeyManager
import javax.net.ssl.X509TrustManager

data class EnrollmentRequest(
    val token: String,
    val mtlsPublicKeyDerBase64: String,
    val wireguardPublicKeyBase64: String,
    val keyAttestationChainBase64: List<String>,
    val keyBackingTier: KeyBackingTier,
    val integrityProvider: String,
    val integrityToken: String?,
    val deviceName: String = "${Build.MANUFACTURER} ${Build.MODEL}".trim(),
)

data class EnrollmentResponse(
    val deviceId: String,
    val assignedIpCidr: String,
    val clientCertificatePem: String,
    val expiresAtEpochMs: Long,
    val controllerWgPublicKey: String,
    val controllerWgEndpoint: String,
    val allowedIps: List<String>,
)

data class RenewalProofBody(
    val signatureBase64: String,
    val timestamp: Long,
    val expiresAt: Long,
)

data class RenewalRequest(
    val csrPem: String,
    val proof: RenewalProofBody,
    val deviceId: String? = null,
)

data class RenewalResponse(
    val clientCertificatePem: String,
    val caCertificatePem: String,
    val certSerial: String?,
    val expiresAtEpochMs: Long,
)

data class MobileDeviceInfo(
    val id: String,
    val userId: String,
    val deviceName: String,
    val assignedIp: String,
    val keyBackingTier: String,
    val enrolledAt: String,
    val lastSeenAt: String?,
    val revoked: Boolean,
)

/**
 * Controller mobile enrollment and device management REST client.
 *
 * Per `docs/security.md`, mTLS clients disable TLS session resumption
 * (`sessionCacheSize = 0`, `ConnectionPool(0, ...)`) so certificate revocations
 * via `DELETE /api/v1/mobile/devices/{id}` take effect on the very next request.
 */
class MobileEnrollmentClient(
    private val baseUrl: String,
    private val pinnedControllerSha256: String? = null,
    private val clientKeyProvider: (() -> Pair<PrivateKey, X509Certificate>?)? = null,
) {
    private val jsonMediaType = "application/json; charset=utf-8".toMediaType()

    /** `POST /api/v1/mobile/enroll` (QR token-authenticated; verifies controller SHA-256 pin). */
    fun enroll(request: EnrollmentRequest): Result<EnrollmentResponse> {
        val bodyJson = JSONObject()
            .put("token", request.token)
            .put("mtls_public_key", request.mtlsPublicKeyDerBase64)
            .put("wireguard_public_key", request.wireguardPublicKeyBase64)
            .put("key_attestation_chain", JSONArray(request.keyAttestationChainBase64))
            .put("key_backing_tier", request.keyBackingTier.wireValue)
            .put("integrity_provider", request.integrityProvider)
            .put("device_name", request.deviceName)
            .apply {
                if (request.integrityToken != null) {
                    put("integrity_token", request.integrityToken)
                }
            }

        val httpReq = Request.Builder()
            .url("${baseUrl.trimEnd('/')}/api/v1/mobile/enroll")
            .post(bodyJson.toString().toRequestBody(jsonMediaType))
            .build()

        return executeJson(buildClient(requireMtls = false), httpReq) { obj ->
            val wg = obj.getJSONObject("wireguard")
            val allowedJson = wg.optJSONArray("allowed_ips")
            val allowed = if (allowedJson != null) {
                List(allowedJson.length()) { i -> allowedJson.getString(i) }
            } else {
                WireGuardTunnelConfig.DEFAULT_MESH_ALLOWED_IPS
            }
            EnrollmentResponse(
                deviceId = obj.getString("device_id"),
                assignedIpCidr = obj.getString("assigned_ip"),
                clientCertificatePem = obj.getString("client_certificate_pem"),
                expiresAtEpochMs = obj.getLong("expires_at_epoch_ms"),
                controllerWgPublicKey = wg.getString("public_key"),
                controllerWgEndpoint = wg.getString("endpoint"),
                allowedIps = allowed,
            )
        }
    }

    /** `POST /api/v1/mobile/renew` (mTLS-authenticated; TLS session resumption disabled). */
    fun renew(request: RenewalRequest): Result<RenewalResponse> {
        val bodyJson = buildRenewalBody(request)
        val httpReq = Request.Builder()
            .url("${baseUrl.trimEnd('/')}/api/v1/mobile/renew")
            .post(bodyJson.toString().toRequestBody(jsonMediaType))
            .build()

        return executeJson(buildClient(requireMtls = true), httpReq) { obj ->
            val certificatePem = obj.getString("mtls_certificate_pem")
            RenewalResponse(
                clientCertificatePem = certificatePem,
                caCertificatePem = obj.getString("ca_certificate_pem"),
                certSerial = obj.optString("cert_serial").takeIf { it.isNotBlank() },
                expiresAtEpochMs = renewalExpiryEpochMs(obj, certificatePem),
            )
        }
    }

    internal fun buildRenewalBody(request: RenewalRequest): JSONObject {
        val proofJson = JSONObject()
            .put("signature", request.proof.signatureBase64)
            .put("timestamp", request.proof.timestamp)
            .put("expires_at", request.proof.expiresAt)
        return JSONObject()
            .put("csr_pem", request.csrPem)
            .put("renew_proof", proofJson)
            .apply {
                if (!request.deviceId.isNullOrBlank()) {
                    put("device_id", request.deviceId)
                }
            }
    }

    private fun renewalExpiryEpochMs(obj: JSONObject, certificatePem: String): Long {
        // The controller returns Unix seconds as a float; older fixtures may
        // carry milliseconds, so accept only implausibly small values as seconds.
        val raw = obj.optDouble("expires_at", Double.NaN)
        if (!raw.isNaN() && raw > 0.0) {
            return if (raw < 100_000_000_000.0) (raw * 1000.0).toLong() else raw.toLong()
        }
        return runCatching {
            val der = java.util.Base64.getMimeDecoder().decode(
                certificatePem
                    .replace("-----BEGIN CERTIFICATE-----", "")
                    .replace("-----END CERTIFICATE-----", ""),
            )
            val certificate = CertificateFactory.getInstance("X.509")
                .generateCertificate(ByteArrayInputStream(der)) as X509Certificate
            certificate.notAfter.time
        }.getOrDefault(0L)
    }

    /** `GET /api/v1/mobile/devices` (mTLS-authenticated). */
    fun listDevices(): Result<List<MobileDeviceInfo>> {
        val httpReq = Request.Builder()
            .url("${baseUrl.trimEnd('/')}/api/v1/mobile/devices")
            .get()
            .build()

        return executeJson(buildClient(requireMtls = true), httpReq) { obj ->
            val arr = obj.optJSONArray("devices") ?: JSONArray()
            List(arr.length()) { idx -> parseDevice(arr.getJSONObject(idx)) }
        }
    }

    /** `GET /api/v1/mobile/devices/{id}` (mTLS-authenticated). */
    fun getDevice(deviceId: String): Result<MobileDeviceInfo> {
        val httpReq = Request.Builder()
            .url("${baseUrl.trimEnd('/')}/api/v1/mobile/devices/$deviceId")
            .get()
            .build()

        return executeJson(buildClient(requireMtls = true), httpReq) { obj ->
            parseDevice(obj)
        }
    }

    /** `DELETE /api/v1/mobile/devices/{id}` (mTLS-authenticated). */
    fun revokeDevice(deviceId: String): Result<Unit> {
        val httpReq = Request.Builder()
            .url("${baseUrl.trimEnd('/')}/api/v1/mobile/devices/$deviceId")
            .delete()
            .build()

        return executeJson(buildClient(requireMtls = true), httpReq) { Unit }
    }

    private fun parseDevice(obj: JSONObject): MobileDeviceInfo = MobileDeviceInfo(
        id = obj.getString("id"),
        userId = obj.optString("user_id", ""),
        deviceName = obj.optString("device_name", "Android"),
        assignedIp = obj.optString("assigned_ip", ""),
        keyBackingTier = obj.optString("key_backing_tier", "tee"),
        enrolledAt = obj.optString("enrolled_at", ""),
        lastSeenAt = obj.optString("last_seen_at", "").ifEmpty { null },
        revoked = obj.optBoolean("revoked", false),
    )

    private fun parseApiError(statusCode: Int, body: String): MobileApiException {
        val detail = runCatching { JSONObject(body).optJSONObject("detail") }.getOrNull()
        val code = detail?.optString("code")?.takeIf { it.isNotBlank() }
        val message = detail?.optString("message")?.takeIf { it.isNotBlank() }
            ?: body
        return MobileApiException(statusCode, message, code)
    }

    private fun <T> executeJson(
        client: OkHttpClient,
        request: Request,
        mapper: (JSONObject) -> T,
    ): Result<T> {
        return try {
            client.newCall(request).execute().use { response ->
                val body = response.body?.string().orEmpty()
                if (!response.isSuccessful) {
                    return Result.failure(
                        parseApiError(response.code, body.ifEmpty { response.message }),
                    )
                }
                val json = if (body.isBlank()) JSONObject() else JSONObject(body)
                Result.success(mapper(json))
            }
        } catch (e: Exception) {
            Result.failure(e)
        }
    }

    internal fun buildClient(requireMtls: Boolean): OkHttpClient {
        val trustManager = createPinningTrustManager(pinnedControllerSha256)
        val keyManagers = if (requireMtls) {
            val pair = clientKeyProvider?.invoke()
                ?: throw IllegalStateException("mTLS client keypair is not provisioned")
            arrayOf(SingleCertKeyManager(pair.first, pair.second))
        } else {
            null
        }

        // Fresh SSLContext with TLS session cache disabled so revocations apply immediately.
        val sslContext = SSLContext.getInstance("TLSv1.3").apply {
            init(keyManagers, arrayOf(trustManager), SecureRandom())
            clientSessionContext.sessionCacheSize = 0
            clientSessionContext.sessionTimeout = 1
        }

        return OkHttpClient.Builder()
            .sslSocketFactory(sslContext.socketFactory, trustManager)
            .connectionPool(ConnectionPool(0, 1, TimeUnit.SECONDS))
            .connectTimeout(15, TimeUnit.SECONDS)
            .readTimeout(20, TimeUnit.SECONDS)
            .build()
    }

    private fun createPinningTrustManager(expectedSha256Hex: String?): X509TrustManager {
        val tmf = TrustManagerFactory.getInstance(TrustManagerFactory.getDefaultAlgorithm()).apply {
            init(null as KeyStore?)
        }
        val systemTm = tmf.trustManagers.filterIsInstance<X509TrustManager>().first()
        if (expectedSha256Hex.isNullOrBlank()) {
            return systemTm
        }

        val normalizedPin = expectedSha256Hex.lowercase()
        return object : X509TrustManager {
            override fun getAcceptedIssuers(): Array<X509Certificate> = systemTm.acceptedIssuers
            override fun checkClientTrusted(chain: Array<X509Certificate>, authType: String) {
                systemTm.checkClientTrusted(chain, authType)
            }

            override fun checkServerTrusted(chain: Array<X509Certificate>, authType: String) {
                val leaf = chain.firstOrNull()
                    ?: throw java.security.cert.CertificateException("empty server certificate chain")
                val digest = MessageDigest.getInstance("SHA-256").digest(leaf.encoded)
                val actualHex = digest.joinToString("") { "%02x".format(it) }
                if (actualHex != normalizedPin) {
                    throw java.security.cert.CertificateException(
                        "controller certificate fingerprint mismatch: expected $normalizedPin, got $actualHex",
                    )
                }
            }
        }
    }

    private class SingleCertKeyManager(
        private val privateKey: PrivateKey,
        private val certificate: X509Certificate,
    ) : X509ExtendedKeyManager() {
        private val alias = "ozma_mtls"
        override fun getClientAliases(keyType: String?, issuers: Array<Principal>?): Array<String> = arrayOf(alias)
        override fun chooseClientAlias(keyType: Array<String>?, issuers: Array<Principal>?, socket: Socket?): String = alias
        override fun getServerAliases(keyType: String?, issuers: Array<Principal>?): Array<String>? = null
        override fun chooseServerAlias(keyType: String?, issuers: Array<Principal>?, socket: Socket?): String? = null
        override fun getCertificateChain(alias: String?): Array<X509Certificate>? =
            if (alias == this.alias) arrayOf(certificate) else null

        override fun getPrivateKey(alias: String?): PrivateKey? =
            if (alias == this.alias) privateKey else null
    }
}

class MobileApiException(
    val statusCode: Int,
    val detailMessage: String,
    val code: String? = null,
) : RuntimeException(
    buildString {
        append("HTTP $statusCode")
        if (!code.isNullOrBlank()) append(" [$code]")
        append(": $detailMessage")
    },
) {
    /** Typed renewal proof/key rejections that must be shown, not blindly retried. */
    val isRenewalProofRejection: Boolean
        get() = code == "invalid_renew_proof" ||
            code == "renew_key_unchanged" ||
            code?.startsWith("renew_proof_") == true
}
