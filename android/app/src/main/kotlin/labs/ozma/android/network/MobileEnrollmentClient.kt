package labs.ozma.android.network

import android.os.Build
import labs.ozma.android.crypto.KeyBackingTier
import labs.ozma.android.crypto.Pkcs10Csr
import labs.ozma.android.vpn.WireGuardTunnelConfig
import okhttp3.ConnectionPool
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import org.json.JSONArray
import org.json.JSONObject
import java.io.ByteArrayInputStream
import java.math.BigInteger
import java.net.Socket
import java.security.KeyFactory
import java.security.KeyStore
import java.security.MessageDigest
import java.security.Principal
import java.security.PrivateKey
import java.security.PublicKey
import java.security.SecureRandom
import java.security.cert.CertificateFactory
import java.security.cert.X509Certificate
import java.security.spec.X509EncodedKeySpec
import java.time.OffsetDateTime
import java.util.Base64
import java.util.concurrent.TimeUnit
import kotlin.math.abs
import kotlin.math.roundToLong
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
    val caCertificatePem: String,
    val certSerial: String,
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
    val certSerial: String,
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
    private companion object {
        const val EXPIRY_MATCH_TOLERANCE_MS = 5 * 60 * 1000L
        const val MIN_PLAUSIBLE_EPOCH_MS = 1_000_000_000_000L
        const val MAX_PLAUSIBLE_EPOCH_MS = 4_102_444_800_000L
    }

    private val jsonMediaType = "application/json; charset=utf-8".toMediaType()

    /** `POST /api/v1/mobile/enroll` (QR token-authenticated; verifies controller SHA-256 pin). */
    fun enroll(request: EnrollmentRequest): Result<EnrollmentResponse> {
        val expectedPublicKey = runCatching {
            publicKeyFromDerBase64(request.mtlsPublicKeyDerBase64)
        }.getOrElse { err ->
            return Result.failure(
                EnrollmentResponseException(
                    EnrollmentErrorCode.INVALID_REQUEST_KEY,
                    "submitted mTLS public key is not a valid P-256 SubjectPublicKeyInfo: ${err.message}",
                ),
            )
        }
        val bodyJson = buildEnrollmentBody(request)
        val httpReq = Request.Builder()
            .url("${baseUrl.trimEnd('/')}/api/v1/mobile/enroll")
            .post(bodyJson.toString().toRequestBody(jsonMediaType))
            .build()

        return executeJson(buildClient(requireMtls = false), httpReq) { obj ->
            parseEnrollmentResponse(obj, expectedPublicKey)
        }
    }

    internal fun buildEnrollmentBody(request: EnrollmentRequest): JSONObject = JSONObject()
        .put("token", request.token)
        .put("wg_public_key", request.wireguardPublicKeyBase64)
        .put("mtls_public_key_pem", publicKeyPemFromDerBase64(request.mtlsPublicKeyDerBase64))
        .put("key_attestation_chain", JSONArray(request.keyAttestationChainBase64))
        .put("key_backing_tier", request.keyBackingTier.wireValue)
        .put("integrity_provider", request.integrityProvider)
        .put("device_name", request.deviceName)
        .put("platform", "android")
        .apply {
            if (!request.integrityToken.isNullOrBlank()) {
                put("attestation_token", request.integrityToken)
            }
        }

    /** `POST /api/v1/mobile/renew` (mTLS-authenticated; TLS session resumption disabled). */
    fun renew(request: RenewalRequest): Result<RenewalResponse> {
        val expectedPublicKey = runCatching {
            Pkcs10Csr.publicKeyFromPem(request.csrPem)
        }.getOrElse { err ->
            return Result.failure(
                EnrollmentResponseException(
                    EnrollmentErrorCode.INVALID_CSR,
                    "renewal CSR does not contain a usable P-256 public key: ${err.message}",
                ),
            )
        }
        val bodyJson = buildRenewalBody(request)
        val httpReq = Request.Builder()
            .url("${baseUrl.trimEnd('/')}/api/v1/mobile/renew")
            .post(bodyJson.toString().toRequestBody(jsonMediaType))
            .build()

        return executeJson(buildClient(requireMtls = true), httpReq) { obj ->
            parseRenewalResponse(obj, expectedPublicKey)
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

    internal fun parseEnrollmentResponse(
        obj: JSONObject,
        expectedPublicKey: PublicKey? = null,
    ): EnrollmentResponse {
        val wg = requiredObject(obj, "wireguard")
        val certificatePem = certificatePem(obj)
        val caCertificatePem = caCertificatePem(obj)
        val validated = validateIssuedCertificate(
            obj = obj,
            certificatePem = certificatePem,
            caCertificatePem = caCertificatePem,
            expectedPublicKey = expectedPublicKey,
        )
        val allowedJson = wg.optJSONArray("allowed_ips")
        val allowed = if (allowedJson != null) {
            List(allowedJson.length()) { i -> allowedJson.getString(i) }
        } else {
            WireGuardTunnelConfig.DEFAULT_MESH_ALLOWED_IPS
        }
        return EnrollmentResponse(
            deviceId = requiredString(obj, "device_id"),
            assignedIpCidr = assignedIpCidr(obj, wg),
            clientCertificatePem = certificatePem,
            caCertificatePem = caCertificatePem,
            certSerial = validated.serialHex,
            expiresAtEpochMs = validated.expiresAtEpochMs,
            controllerWgPublicKey = controllerWgPublicKey(wg),
            controllerWgEndpoint = requiredString(wg, "endpoint"),
            allowedIps = allowed,
        )
    }

    internal fun parseRenewalResponse(
        obj: JSONObject,
        expectedPublicKey: PublicKey,
    ): RenewalResponse {
        val certificatePem = certificatePem(obj)
        val caCertificatePem = caCertificatePem(obj)
        val validated = validateIssuedCertificate(
            obj = obj,
            certificatePem = certificatePem,
            caCertificatePem = caCertificatePem,
            expectedPublicKey = expectedPublicKey,
        )
        return RenewalResponse(
            clientCertificatePem = certificatePem,
            caCertificatePem = caCertificatePem,
            certSerial = validated.serialHex,
            expiresAtEpochMs = validated.expiresAtEpochMs,
        )
    }

    private data class ValidatedCertificate(
        val serialHex: String,
        val expiresAtEpochMs: Long,
    )

    private fun validateIssuedCertificate(
        obj: JSONObject,
        certificatePem: String,
        caCertificatePem: String,
        expectedPublicKey: PublicKey?,
    ): ValidatedCertificate {
        val leaf = parseLeafCertificate(certificatePem)
        if (leaf.basicConstraints != -1) {
            throw EnrollmentResponseException(
                EnrollmentErrorCode.INVALID_CERTIFICATE,
                "controller returned a CA certificate where a client leaf was expected",
            )
        }
        if (expectedPublicKey != null &&
            !leaf.publicKey.encoded.contentEquals(expectedPublicKey.encoded)
        ) {
            throw EnrollmentResponseException(
                EnrollmentErrorCode.CERT_KEY_MISMATCH,
                "issued certificate public key does not match the enrolled/CSR key",
            )
        }

        val ca = parseCaCertificate(caCertificatePem, leaf)
        val serialText = requiredString(obj, "cert_serial").trim()
        val responseSerial = parseSerialHex(serialText)
        if (responseSerial != leaf.serialNumber) {
            throw EnrollmentResponseException(
                EnrollmentErrorCode.CERT_SERIAL_MISMATCH,
                "cert_serial $serialText does not match the issued certificate serial " +
                    leaf.serialNumber.toString(16),
            )
        }

        val expiresAtEpochMs = parseExpiryEpochMs(obj)
        if (abs(expiresAtEpochMs - leaf.notAfter.time) > EXPIRY_MATCH_TOLERANCE_MS) {
            throw EnrollmentResponseException(
                EnrollmentErrorCode.EXPIRY_MISMATCH,
                "expires_at does not match the issued certificate notAfter",
            )
        }

        return ValidatedCertificate(
            serialHex = leaf.serialNumber.toString(16),
            expiresAtEpochMs = expiresAtEpochMs,
        )
    }

    private fun certificatePem(obj: JSONObject): String =
        selectPemField(obj, "mtls_certificate_pem", "client_certificate_pem", "client certificate")

    private fun caCertificatePem(obj: JSONObject): String =
        selectPemField(obj, "ca_certificate_pem", null, "CA certificate")

    private fun selectPemField(
        obj: JSONObject,
        currentField: String,
        legacyField: String?,
        label: String,
    ): String {
        val current = obj.opt(currentField)
            ?.takeIf { it != JSONObject.NULL }
            ?.toString()
            ?.trim()
            ?.takeIf { it.isNotEmpty() }
        val legacy = legacyField?.let {
            obj.opt(it)
                ?.takeIf { value -> value != JSONObject.NULL }
                ?.toString()
                ?.trim()
                ?.takeIf { value -> value.isNotEmpty() }
        }
        if (current != null && legacy != null && current != legacy) {
            throw EnrollmentResponseException(
                EnrollmentErrorCode.AMBIGUOUS_CERTIFICATE,
                "response contains conflicting $currentField and $legacyField values",
            )
        }
        return current ?: legacy ?: throw EnrollmentResponseException(
            if (legacyField == null) {
                EnrollmentErrorCode.MISSING_CA_CERTIFICATE
            } else {
                EnrollmentErrorCode.MISSING_CERTIFICATE
            },
            "response is missing the $label PEM",
        )
    }

    private fun parseLeafCertificate(pem: String): X509Certificate {
        val certificates = parseCertificates(pem, EnrollmentErrorCode.INVALID_CERTIFICATE)
        return certificates.first()
    }

    private fun parseCaCertificate(pem: String, leaf: X509Certificate): X509Certificate {
        val candidates = parseCertificates(pem, EnrollmentErrorCode.INVALID_CA_CERTIFICATE)
        val authorities = candidates.filter { it.basicConstraints >= 0 }
        if (authorities.isEmpty()) {
            throw EnrollmentResponseException(
                EnrollmentErrorCode.INVALID_CA_CERTIFICATE,
                "ca_certificate_pem does not contain a CA certificate",
            )
        }
        return authorities.firstOrNull { ca ->
            leaf.issuerX500Principal == ca.subjectX500Principal &&
                runCatching { leaf.verify(ca.publicKey) }.isSuccess
        } ?: throw EnrollmentResponseException(
            EnrollmentErrorCode.CA_SIGNATURE_MISMATCH,
            "issued certificate is not signed by the returned CA certificate",
        )
    }

    private fun parseCertificates(
        pem: String,
        errorCode: EnrollmentErrorCode,
    ): List<X509Certificate> {
        val certificates = try {
            CertificateFactory.getInstance("X.509")
                .generateCertificates(ByteArrayInputStream(pem.toByteArray(Charsets.UTF_8)))
                .filterIsInstance<X509Certificate>()
        } catch (err: Exception) {
            throw EnrollmentResponseException(errorCode, "invalid certificate PEM: ${err.message}")
        }
        if (certificates.isEmpty()) {
            throw EnrollmentResponseException(errorCode, "certificate PEM contains no X.509 certificates")
        }
        return certificates
    }

    private fun parseSerialHex(value: String): BigInteger {
        val normalized = value.removePrefix("0x").removePrefix("0X")
        val serial = runCatching { BigInteger(normalized, 16) }.getOrNull()
        if (serial == null || serial.signum() <= 0) {
            throw EnrollmentResponseException(
                EnrollmentErrorCode.INVALID_CERT_SERIAL,
                "cert_serial is not a positive hexadecimal serial number",
            )
        }
        return serial
    }

    private fun parseExpiryEpochMs(obj: JSONObject): Long {
        val current = obj.opt("expires_at")
        if (current != null && current != JSONObject.NULL) {
            return parseUnixSeconds(current)
        }
        val legacy = obj.opt("expires_at_epoch_ms")
        if (legacy != null && legacy != JSONObject.NULL) {
            return parseEpochMillis(legacy)
        }
        throw EnrollmentResponseException(
            EnrollmentErrorCode.MISSING_EXPIRY,
            "response is missing expires_at (Unix seconds or RFC 3339)",
        )
    }

    private fun parseUnixSeconds(value: Any): Long {
        if (value is Number) {
            return secondsToEpochMs(value.toDouble())
        }
        val text = value.toString().trim()
        runCatching { OffsetDateTime.parse(text).toInstant().toEpochMilli() }
            .getOrNull()
            ?.let { return validateEpochMs(it) }
        val seconds = text.toDoubleOrNull()
            ?: throw EnrollmentResponseException(
                EnrollmentErrorCode.INVALID_EXPIRY,
                "expires_at is neither Unix seconds nor an RFC 3339 timestamp",
            )
        return secondsToEpochMs(seconds)
    }

    private fun parseEpochMillis(value: Any): Long {
        val millis = when (value) {
            is Number -> value.toDouble().roundToLong()
            else -> value.toString().trim().toDoubleOrNull()?.roundToLong()
                ?: throw EnrollmentResponseException(
                    EnrollmentErrorCode.INVALID_EXPIRY,
                    "expires_at_epoch_ms is not numeric",
                )
        }
        if (millis !in MIN_PLAUSIBLE_EPOCH_MS..MAX_PLAUSIBLE_EPOCH_MS) {
            throw EnrollmentResponseException(
                EnrollmentErrorCode.INVALID_EXPIRY,
                "expires_at_epoch_ms is outside the supported range",
            )
        }
        return millis
    }

    private fun secondsToEpochMs(seconds: Double): Long {
        if (!seconds.isFinite() || seconds <= 0.0) {
            throw EnrollmentResponseException(
                EnrollmentErrorCode.INVALID_EXPIRY,
                "expires_at is not a positive Unix timestamp",
            )
        }
        return validateEpochMs((seconds * 1000.0).roundToLong())
    }

    private fun validateEpochMs(epochMs: Long): Long {
        if (epochMs !in MIN_PLAUSIBLE_EPOCH_MS..MAX_PLAUSIBLE_EPOCH_MS) {
            throw EnrollmentResponseException(
                EnrollmentErrorCode.INVALID_EXPIRY,
                "expires_at is outside the supported range",
            )
        }
        return epochMs
    }

    private fun requiredObject(obj: JSONObject, field: String): JSONObject =
        obj.optJSONObject(field) ?: throw EnrollmentResponseException(
            EnrollmentErrorCode.MISSING_FIELD,
            "response is missing the $field object",
        )

    private fun requiredString(obj: JSONObject, field: String): String =
        obj.opt(field)
            ?.takeIf { it != JSONObject.NULL }
            ?.toString()
            ?.trim()
            ?.takeIf { it.isNotEmpty() }
            ?: throw EnrollmentResponseException(
                EnrollmentErrorCode.MISSING_FIELD,
                "response is missing $field",
            )

    private fun assignedIpCidr(obj: JSONObject, wg: JSONObject): String {
        val topLevel = requiredStringOrNull(obj, "assigned_ip")
        val wireguard = requiredStringOrNull(wg, "assigned_ip")
        if (topLevel != null && wireguard != null && topLevel != wireguard &&
            "$topLevel/32" != wireguard
        ) {
            throw EnrollmentResponseException(
                EnrollmentErrorCode.AMBIGUOUS_FIELD,
                "response contains conflicting assigned_ip values",
            )
        }
        return wireguard ?: topLevel ?: throw EnrollmentResponseException(
            EnrollmentErrorCode.MISSING_FIELD,
            "response is missing assigned_ip",
        )
    }

    private fun controllerWgPublicKey(wg: JSONObject): String {
        val current = requiredStringOrNull(wg, "controller_public_key")
        val legacy = requiredStringOrNull(wg, "public_key")
        if (current != null && legacy != null && current != legacy) {
            throw EnrollmentResponseException(
                EnrollmentErrorCode.AMBIGUOUS_FIELD,
                "response contains conflicting WireGuard controller public keys",
            )
        }
        return current ?: legacy ?: throw EnrollmentResponseException(
            EnrollmentErrorCode.MISSING_FIELD,
            "response is missing wireguard.controller_public_key",
        )
    }

    private fun requiredStringOrNull(obj: JSONObject, field: String): String? =
        obj.opt(field)
            ?.takeIf { it != JSONObject.NULL }
            ?.toString()
            ?.trim()
            ?.takeIf { it.isNotEmpty() }

    private fun publicKeyPemFromDerBase64(derBase64: String): String {
        val der = try {
            Base64.getDecoder().decode(derBase64)
        } catch (err: IllegalArgumentException) {
            throw EnrollmentResponseException(
                EnrollmentErrorCode.INVALID_REQUEST_KEY,
                "mTLS public key is not valid base64",
            )
        }
        val body = Base64.getMimeEncoder(64, "\n".toByteArray())
            .encodeToString(der)
        return "-----BEGIN PUBLIC KEY-----\n$body\n-----END PUBLIC KEY-----\n"
    }

    private fun publicKeyFromDerBase64(derBase64: String): PublicKey {
        val der = Base64.getDecoder().decode(derBase64)
        return KeyFactory.getInstance("EC").generatePublic(X509EncodedKeySpec(der))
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

/** Typed malformed/inconsistent mobile enrollment or renewal response. */
class EnrollmentResponseException(
    val code: EnrollmentErrorCode,
    message: String,
) : Exception(message)

enum class EnrollmentErrorCode {
    INVALID_REQUEST_KEY,
    INVALID_CSR,
    MISSING_FIELD,
    AMBIGUOUS_FIELD,
    MISSING_CERTIFICATE,
    AMBIGUOUS_CERTIFICATE,
    INVALID_CERTIFICATE,
    CERT_KEY_MISMATCH,
    MISSING_CA_CERTIFICATE,
    INVALID_CA_CERTIFICATE,
    CA_SIGNATURE_MISMATCH,
    INVALID_CERT_SERIAL,
    CERT_SERIAL_MISMATCH,
    MISSING_EXPIRY,
    INVALID_EXPIRY,
    EXPIRY_MISMATCH,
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
