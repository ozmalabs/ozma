package labs.ozma.android.crypto

import android.content.Context
import android.os.Build
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyInfo
import android.security.keystore.KeyProperties
import android.security.keystore.StrongBoxUnavailableException
import android.util.Base64
import java.io.ByteArrayInputStream
import java.security.KeyFactory
import java.security.KeyPair
import java.security.KeyPairGenerator
import java.security.KeyStore
import java.security.PrivateKey
import java.security.SecureRandom
import java.security.cert.CertificateFactory
import java.security.cert.X509Certificate
import java.security.spec.ECGenParameterSpec
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

enum class KeyBackingTier(val wireValue: String) {
    STRONGBOX("strongbox"),
    TEE("tee"),
    SOFTWARE("software"),
}

data class MtlsIdentity(
    val publicKeyDerBase64: String,
    val attestationChainBase64: List<String>,
    val backingTier: KeyBackingTier,
)

data class WireGuardKeyMaterial(
    val publicKeyBase64: String,
    val encryptedPrivateKeyBase64: String,
    val ivBase64: String,
    val nativeKeystoreBacked: Boolean,
)

/**
 * Manages hardware-backed mobile credentials per `docs/security.md`:
 * - P-256 mTLS keypair in AndroidKeyStore (StrongBox preferred, TEE fallback) + Key Attestation chain.
 * - X25519 WireGuard keypair (API 31+ native Keystore where supported, or AES-256-GCM Keystore-wrapped).
 */
class KeystoreIdentityManager(private val context: Context) {

    companion object {
        private const val ANDROID_KEYSTORE = "AndroidKeyStore"
        private const val MTLS_KEY_ALIAS = "ozma_mtls_p256"
        private const val WG_WRAP_ALIAS = "ozma_wg_wrap_aes"
        private const val WG_NATIVE_ALIAS = "ozma_wg_x25519"
        private const val PREFS_NAME = "ozma_identity_prefs"
        private const val PREF_MTLS_CERT_PEM = "mtls_cert_pem"
        private const val PREF_WG_PUB = "wg_public_key"
        private const val PREF_WG_PRIV_ENC = "wg_priv_encrypted"
        private const val PREF_WG_PRIV_IV = "wg_priv_iv"
        private const val PREF_WG_NATIVE = "wg_native_keystore"
        private const val PREF_BACKING_TIER = "mtls_backing_tier"
        private const val GCM_TAG_BITS = 128
    }

    private val prefs by lazy {
        context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
    }

    /**
     * Generates (or replaces) the P-256 mTLS keypair in `AndroidKeyStore` with the given
     * [attestationChallenge] and returns the public key + Key Attestation certificate chain.
     */
    fun generateMtlsKeypair(attestationChallenge: ByteArray): MtlsIdentity {
        val (keyPair, tier) = generateP256InKeystore(attestationChallenge)
        val keyStore = KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }
        val chain = keyStore.getCertificateChain(MTLS_KEY_ALIAS)
            ?.map { Base64.encodeToString(it.encoded, Base64.NO_WRAP) }
            ?: emptyList()

        prefs.edit().putString(PREF_BACKING_TIER, tier.wireValue).apply()

        return MtlsIdentity(
            publicKeyDerBase64 = Base64.encodeToString(keyPair.public.encoded, Base64.NO_WRAP),
            attestationChainBase64 = chain,
            backingTier = tier,
        )
    }

    private fun generateP256InKeystore(challenge: ByteArray): Pair<KeyPair, KeyBackingTier> {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            try {
                val kp = buildAndGenerateP256(challenge, strongBox = true)
                return kp to resolveBackingTier(kp.private, KeyBackingTier.STRONGBOX)
            } catch (_: StrongBoxUnavailableException) {
                // Fall back to TEE-backed Keystore.
            } catch (_: Exception) {
                // Some devices throw ProviderException instead of StrongBoxUnavailableException.
            }
        }
        val kp = buildAndGenerateP256(challenge, strongBox = false)
        return kp to resolveBackingTier(kp.private, KeyBackingTier.TEE)
    }

    private fun buildAndGenerateP256(challenge: ByteArray, strongBox: Boolean): KeyPair {
        val generator = KeyPairGenerator.getInstance(KeyProperties.KEY_ALGORITHM_EC, ANDROID_KEYSTORE)
        val builder = KeyGenParameterSpec.Builder(
            MTLS_KEY_ALIAS,
            KeyProperties.PURPOSE_SIGN or KeyProperties.PURPOSE_VERIFY,
        )
            .setAlgorithmParameterSpec(ECGenParameterSpec("secp256r1"))
            .setDigests(KeyProperties.DIGEST_SHA256, KeyProperties.DIGEST_SHA384)
            .setAttestationChallenge(challenge)

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P && strongBox) {
            builder.setIsStrongBoxBacked(true)
        }

        generator.initialize(builder.build())
        return generator.generateKeyPair()
    }

    private fun resolveBackingTier(privateKey: PrivateKey, defaultTier: KeyBackingTier): KeyBackingTier {
        return try {
            val factory = KeyFactory.getInstance(privateKey.algorithm, ANDROID_KEYSTORE)
            val info = factory.getKeySpec(privateKey, KeyInfo::class.java)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                when (info.securityLevel) {
                    KeyProperties.SECURITY_LEVEL_STRONGBOX -> KeyBackingTier.STRONGBOX
                    KeyProperties.SECURITY_LEVEL_TRUSTED_ENVIRONMENT -> KeyBackingTier.TEE
                    else -> KeyBackingTier.SOFTWARE
                }
            } else {
                @Suppress("DEPRECATION")
                if (info.isInsideSecureHardware) defaultTier else KeyBackingTier.SOFTWARE
            }
        } catch (_: Exception) {
            defaultTier
        }
    }

    /**
     * Generates or loads the WireGuard X25519 keypair.
     * On API 31+, attempts Keystore X25519 generation; otherwise wraps a 32-byte X25519
     * private key using a hardware-backed AES-256-GCM key in `AndroidKeyStore`.
     */
    fun getOrCreateWireGuardKeypair(): WireGuardKeyMaterial {
        val existingPub = prefs.getString(PREF_WG_PUB, null)
        val existingEnc = prefs.getString(PREF_WG_PRIV_ENC, null)
        val existingIv = prefs.getString(PREF_WG_PRIV_IV, null)
        val existingNative = prefs.getBoolean(PREF_WG_NATIVE, false)
        if (existingPub != null && existingEnc != null && existingIv != null) {
            return WireGuardKeyMaterial(existingPub, existingEnc, existingIv, existingNative)
        }

        // Attempt native X25519 in AndroidKeyStore on API 31+ where supported.
        val nativeAttempt = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            tryGenerateNativeX25519()
        } else {
            null
        }
        if (nativeAttempt != null) {
            val pubBase64 = Base64.encodeToString(nativeAttempt.public.encoded, Base64.NO_WRAP)
            prefs.edit()
                .putString(PREF_WG_PUB, pubBase64)
                .putString(PREF_WG_PRIV_ENC, "")
                .putString(PREF_WG_PRIV_IV, "")
                .putBoolean(PREF_WG_NATIVE, true)
                .apply()
            return WireGuardKeyMaterial(pubBase64, "", "", nativeKeystoreBacked = true)
        }

        // Fallback: generate X25519 keypair via WireGuard KeyPair or raw 32-byte clamp
        // and encrypt the private key with a Keystore AES-256-GCM wrapping key.
        val wgKeyPair = com.wireguard.crypto.KeyPair()
        val privBytes = wgKeyPair.privateKey.bytes
        val pubBase64 = wgKeyPair.publicKey.toBase64()

        val wrappingKey = getOrCreateAesWrappingKey()
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.ENCRYPT_MODE, wrappingKey)
        val encryptedPriv = cipher.doFinal(privBytes)
        val ivBase64 = Base64.encodeToString(cipher.iv, Base64.NO_WRAP)
        val encBase64 = Base64.encodeToString(encryptedPriv, Base64.NO_WRAP)

        privBytes.fill(0)

        prefs.edit()
            .putString(PREF_WG_PUB, pubBase64)
            .putString(PREF_WG_PRIV_ENC, encBase64)
            .putString(PREF_WG_PRIV_IV, ivBase64)
            .putBoolean(PREF_WG_NATIVE, false)
            .apply()

        return WireGuardKeyMaterial(pubBase64, encBase64, ivBase64, nativeKeystoreBacked = false)
    }

    /** Decrypts the stored WireGuard private key in memory for tunnel configuration. */
    fun decryptWireGuardPrivateKeyBase64(): String? {
        val encBase64 = prefs.getString(PREF_WG_PRIV_ENC, null) ?: return null
        val ivBase64 = prefs.getString(PREF_WG_PRIV_IV, null) ?: return null
        if (encBase64.isEmpty() || ivBase64.isEmpty()) return null

        val wrappingKey = getOrCreateAesWrappingKey()
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        val spec = GCMParameterSpec(GCM_TAG_BITS, Base64.decode(ivBase64, Base64.NO_WRAP))
        cipher.init(Cipher.DECRYPT_MODE, wrappingKey, spec)
        val privBytes = cipher.doFinal(Base64.decode(encBase64, Base64.NO_WRAP))
        return try {
            com.wireguard.crypto.Key.fromBytes(privBytes).toBase64()
        } finally {
            privBytes.fill(0)
        }
    }

    private fun tryGenerateNativeX25519(): KeyPair? {
        return try {
            val generator = KeyPairGenerator.getInstance("XDH", ANDROID_KEYSTORE)
            val spec = KeyGenParameterSpec.Builder(
                WG_NATIVE_ALIAS,
                KeyProperties.PURPOSE_AGREE_KEY,
            ).build()
            generator.initialize(spec)
            generator.generateKeyPair()
        } catch (_: Exception) {
            null
        }
    }

    private fun getOrCreateAesWrappingKey(): SecretKey {
        val keyStore = KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }
        val existing = keyStore.getKey(WG_WRAP_ALIAS, null) as? SecretKey
        if (existing != null) return existing

        val generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, ANDROID_KEYSTORE)
        val spec = KeyGenParameterSpec.Builder(
            WG_WRAP_ALIAS,
            KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT,
        )
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
            .setKeySize(256)
            .build()
        generator.init(spec)
        return generator.generateKey()
    }

    fun storeSignedMtlsCertificatePem(certPem: String) {
        prefs.edit().putString(PREF_MTLS_CERT_PEM, certPem).apply()
    }

    /** Clears stored certificates, wrapped keys, and AndroidKeyStore aliases. */
    fun resetIdentity() {
        prefs.edit().clear().apply()
        runCatching {
            val keyStore = KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }
            listOf(MTLS_KEY_ALIAS, WG_WRAP_ALIAS, WG_NATIVE_ALIAS).forEach { alias ->
                if (keyStore.containsAlias(alias)) {
                    keyStore.deleteEntry(alias)
                }
            }
        }
    }

    fun loadMtlsPrivateKey(): PrivateKey? {
        val keyStore = KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }
        return keyStore.getKey(MTLS_KEY_ALIAS, null) as? PrivateKey
    }

    fun loadMtlsCertificate(): X509Certificate? {
        val pem = prefs.getString(PREF_MTLS_CERT_PEM, null) ?: return null
        return parsePemCertificate(pem)
    }

    fun getRecordedBackingTier(): KeyBackingTier {
        val raw = prefs.getString(PREF_BACKING_TIER, null)
        return KeyBackingTier.entries.firstOrNull { it.wireValue == raw } ?: KeyBackingTier.TEE
    }

    fun generateRandomChallenge(numBytes: Int = 32): ByteArray {
        val buf = ByteArray(numBytes)
        SecureRandom().nextBytes(buf)
        return buf
    }

    private fun parsePemCertificate(pem: String): X509Certificate {
        val clean = pem
            .replace("-----BEGIN CERTIFICATE-----", "")
            .replace("-----END CERTIFICATE-----", "")
            .replace("\\s".toRegex(), "")
        val der = Base64.decode(clean, Base64.DEFAULT)
        val cf = CertificateFactory.getInstance("X.509")
        return cf.generateCertificate(ByteArrayInputStream(der)) as X509Certificate
    }
}
