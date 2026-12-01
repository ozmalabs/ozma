package labs.ozma.android.onboarding

import android.content.Intent
import android.nfc.NdefMessage
import android.nfc.NfcAdapter
import android.os.Build
import labs.ozma.android.ffi.EnrollmentUriData
import labs.ozma.android.ffi.OzmaNative
import org.json.JSONObject
import java.net.URLDecoder

enum class NodeOnboardingFormat {
    NODE_ENROLL_URI,
    JSON_TOKEN,
}

sealed class OnboardingPayload {
    data class PhoneEnrollment(
        val rawUri: String,
        val parsed: EnrollmentUriData,
    ) : OnboardingPayload()

    data class NodeOrDisplayStick(
        val rawPayload: String,
        val token: String,
        val hardwareTarget: String? = null,
        val nodeName: String? = null,
        val endpoint: String? = null,
        val sourceFormat: NodeOnboardingFormat,
    ) : OnboardingPayload()
}

/**
 * Pure-Kotlin classifier and parser distinguishing mobile phone enrollment URIs
 * (`ozma-enroll://v1/...`) from Display Stick / SBC node onboarding payloads
 * (`ozma-node-enroll://v1/...` or JSON onboarding tokens), plus NFC NDEF extraction helpers.
 */
object QrAndNfcOnboarding {

    private const val PHONE_SCHEME = "ozma-enroll://"
    private const val NODE_SCHEME = "ozma-node-enroll://"
    private const val EXPECTED_VERSION = "v1"
    private const val MIN_TOKEN_LEN = 8

    private const val TNF_WELL_KNOWN: Short = 1
    private const val TNF_MIME_MEDIA: Short = 2
    private const val TNF_ABSOLUTE_URI: Short = 3
    private val RTD_URI_BYTES = byteArrayOf(0x55) // 'U'
    private val RTD_TEXT_BYTES = byteArrayOf(0x54) // 'T'

    // NFC Forum URI Record Type Definition prefix table (subset + common schemes).
    private val NDEF_URI_PREFIXES = arrayOf(
        "",
        "http://www.",
        "https://www.",
        "http://",
        "https://",
        "tel:",
        "mailto:",
        "ftp://anonymous:anonymous@",
        "ftp://ftp.",
        "ftps://",
        "sftp://",
        "smb://",
        "nfs://",
        "ftp://",
        "dav://",
        "news:",
        "telnet://",
        "imap:",
        "rtsp://",
        "urn:",
        "pop:",
        "sip:",
        "sips:",
        "tftp:",
        "btspp://",
        "btl2cap://",
        "btgoep://",
        "tcpobex://",
        "irdaobex://",
        "file://",
        "urn:epc:id:",
        "urn:epc:tag:",
        "urn:epc:pat:",
        "urn:epc:raw:",
        "urn:epc:",
        "urn:nfc:",
    )

    fun classifyAndParse(rawPayload: String): Result<OnboardingPayload> {
        val trimmed = rawPayload.trim()
        if (trimmed.isEmpty()) {
            return Result.failure(IllegalArgumentException("Onboarding payload is empty"))
        }

        return when {
            trimmed.startsWith(PHONE_SCHEME, ignoreCase = true) -> {
                OzmaNative.parseEnrollmentUriSafe(trimmed).map { parsed ->
                    OnboardingPayload.PhoneEnrollment(rawUri = trimmed, parsed = parsed)
                }
            }
            trimmed.startsWith(NODE_SCHEME, ignoreCase = true) -> {
                parseNodeEnrollUri(trimmed)
            }
            trimmed.startsWith("{") -> {
                parseJsonOnboardingToken(trimmed)
            }
            else -> {
                Result.failure(
                    IllegalArgumentException(
                        "Unsupported onboarding payload: expected ozma-enroll://, ozma-node-enroll://, or JSON token",
                    ),
                )
            }
        }
    }

    private fun parseNodeEnrollUri(uri: String): Result<OnboardingPayload.NodeOrDisplayStick> {
        val withoutScheme = uri.substring(NODE_SCHEME.length)
        val queryIdx = withoutScheme.indexOf('?')
        val pathPart = if (queryIdx >= 0) withoutScheme.substring(0, queryIdx) else withoutScheme
        val queryPart = if (queryIdx >= 0) withoutScheme.substring(queryIdx + 1) else ""

        val segments = pathPart.split('/').filter { it.isNotEmpty() }
        if (segments.size < 2) {
            return Result.failure(
                IllegalArgumentException("ozma-node-enroll URI must include version and token"),
            )
        }
        val version = segments[0]
        if (version != EXPECTED_VERSION) {
            return Result.failure(IllegalArgumentException("Unsupported node onboarding version: $version"))
        }
        val token = segments[1]
        if (token.length < MIN_TOKEN_LEN) {
            return Result.failure(IllegalArgumentException("Node onboarding token is too short"))
        }

        val queryParams = parseQueryParams(queryPart)
        val hardwareTarget = queryParams["target"]
            ?: queryParams["hardware_target"]
            ?: segments.getOrNull(2)?.takeIf { it.isNotBlank() }
        val endpoint = queryParams["endpoint"]
            ?: segments.getOrNull(3)?.takeIf { it.isNotBlank() }
        val nodeName = queryParams["name"] ?: queryParams["node_id"]

        return Result.success(
            OnboardingPayload.NodeOrDisplayStick(
                rawPayload = uri,
                token = token,
                hardwareTarget = hardwareTarget,
                nodeName = nodeName,
                endpoint = endpoint,
                sourceFormat = NodeOnboardingFormat.NODE_ENROLL_URI,
            ),
        )
    }

    private fun parseJsonOnboardingToken(rawJson: String): Result<OnboardingPayload.NodeOrDisplayStick> {
        return try {
            val obj = JSONObject(rawJson)
            val token = obj.optString("token", "")
                .ifEmpty { obj.optString("onboarding_token", "") }
                .ifEmpty { obj.optString("enroll_token", "") }
                .trim()
            if (token.length < MIN_TOKEN_LEN) {
                return Result.failure(
                    IllegalArgumentException("JSON onboarding payload missing valid token"),
                )
            }
            val hardwareTarget = obj.optString("hardware_target", "")
                .ifEmpty { obj.optString("hardwareTarget", "") }
                .ifEmpty { obj.optString("target", "") }
                .ifEmpty { null }
            val nodeName = obj.optString("name", "")
                .ifEmpty { obj.optString("node_name", "") }
                .ifEmpty { obj.optString("display_stick_id", "") }
                .ifEmpty { obj.optString("node_id", "") }
                .ifEmpty { null }
            val endpoint = obj.optString("endpoint", "")
                .ifEmpty { obj.optString("controller_endpoint", "") }
                .ifEmpty { null }

            Result.success(
                OnboardingPayload.NodeOrDisplayStick(
                    rawPayload = rawJson,
                    token = token,
                    hardwareTarget = hardwareTarget,
                    nodeName = nodeName,
                    endpoint = endpoint,
                    sourceFormat = NodeOnboardingFormat.JSON_TOKEN,
                ),
            )
        } catch (e: Exception) {
            Result.failure(IllegalArgumentException("Invalid JSON onboarding payload: ${e.message}", e))
        }
    }

    private fun parseQueryParams(query: String): Map<String, String> {
        if (query.isBlank()) return emptyMap()
        val result = linkedMapOf<String, String>()
        for (pair in query.split('&')) {
            val eqIdx = pair.indexOf('=')
            if (eqIdx <= 0) continue
            val key = URLDecoder.decode(pair.substring(0, eqIdx), "UTF-8")
            val value = URLDecoder.decode(pair.substring(eqIdx + 1), "UTF-8")
            if (value.isNotBlank()) {
                result[key] = value
            }
        }
        return result
    }

    /**
     * Pure-Kotlin NDEF record payload decoder for URI (`RTD_URI`), Text (`RTD_TEXT`),
     * MIME media (`application/json`, `text/plain`), and absolute URI records.
     */
    fun decodeNdefRecordPayload(tnf: Short, type: ByteArray, payload: ByteArray): String? {
        if (payload.isEmpty() && type.isEmpty()) return null
        return when (tnf) {
            TNF_WELL_KNOWN -> {
                when {
                    type.contentEquals(RTD_URI_BYTES) -> {
                        if (payload.isEmpty()) return null
                        val prefixCode = payload[0].toInt() and 0xFF
                        val prefix = NDEF_URI_PREFIXES.getOrElse(prefixCode) { "" }
                        val rest = String(payload, 1, payload.size - 1, Charsets.UTF_8)
                        (prefix + rest).trim().ifEmpty { null }
                    }
                    type.contentEquals(RTD_TEXT_BYTES) -> {
                        if (payload.isEmpty()) return null
                        val status = payload[0].toInt() and 0xFF
                        val isUtf16 = (status and 0x80) != 0
                        val langLen = status and 0x3F
                        val textOffset = 1 + langLen
                        if (textOffset >= payload.size) return null
                        val charset = if (isUtf16) Charsets.UTF_16 else Charsets.UTF_8
                        String(payload, textOffset, payload.size - textOffset, charset)
                            .trim()
                            .ifEmpty { null }
                    }
                    else -> null
                }
            }
            TNF_MIME_MEDIA -> {
                val mime = String(type, Charsets.US_ASCII).lowercase()
                if (mime == "application/json" ||
                    mime == "text/plain" ||
                    mime == "application/vnd.ozma.onboarding"
                ) {
                    String(payload, Charsets.UTF_8).trim().ifEmpty { null }
                } else {
                    null
                }
            }
            TNF_ABSOLUTE_URI -> {
                val uriFromType = String(type, Charsets.UTF_8).trim()
                uriFromType.ifEmpty { String(payload, Charsets.UTF_8).trim().ifEmpty { null } }
            }
            else -> null
        }
    }

    /**
     * Extracts an onboarding URI or JSON payload from an NFC [NfcAdapter.ACTION_NDEF_DISCOVERED]
     * (or tech/tag discovered) [Intent].
     */
    fun extractPayloadFromNfcIntent(intent: Intent?): String? {
        if (intent == null) return null
        val action = intent.action
        val isNfcAction = action == NfcAdapter.ACTION_NDEF_DISCOVERED ||
            action == NfcAdapter.ACTION_TECH_DISCOVERED ||
            action == NfcAdapter.ACTION_TAG_DISCOVERED
        if (!isNfcAction) return null

        val rawMessages: Array<NdefMessage>? = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            intent.getParcelableArrayExtra(NfcAdapter.EXTRA_NDEF_MESSAGES, NdefMessage::class.java)
        } else {
            @Suppress("DEPRECATION")
            intent.getParcelableArrayExtra(NfcAdapter.EXTRA_NDEF_MESSAGES)
                ?.mapNotNull { it as? NdefMessage }
                ?.toTypedArray()
        }

        if (rawMessages != null) {
            for (msg in rawMessages) {
                for (record in msg.records) {
                    val uriFromRecord = record.toUri()?.toString()?.trim()
                    if (!uriFromRecord.isNullOrEmpty()) {
                        return uriFromRecord
                    }
                    val decoded = decodeNdefRecordPayload(record.tnf, record.type, record.payload)
                    if (!decoded.isNullOrEmpty()) {
                        return decoded
                    }
                }
            }
        }

        return intent.dataString?.trim()?.ifEmpty { null }
    }
}
