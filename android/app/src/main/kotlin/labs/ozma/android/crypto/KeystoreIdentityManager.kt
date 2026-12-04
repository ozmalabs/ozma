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
 * In-flight certificate rotation. The old key alias and certificate stay
 * untouched until the controller returns a replacement; [newKeyAlias] holds the
 * fresh P-256 key that signed [csrPem].
 */
data class PendingMtlsRenewal(
    val csrPem: String,
    val newKeyAlias: String,
    val oldKeyAlias: String,
    val oldPrivateKey: PrivateKey,
    val oldCertificate: X509Certificate,
    val identity: CertificateIdentity,
    val newPublicKey: java.security.PublicKey,
    val newSpkiSha256: String,
    val newBackingTier: KeyBackingTier,
)

/**
 * Manages hardware-backed mobile credentials per `docs/security.md`:
 * - P-256 mTLS keypair in AndroidKeyStore (StrongBox preferred, TEE fallback) + Key Attestation chain.
 * - X25519 WireGuard keypair (API 31+ native Keystore where supported, or AES-256-GCM Keystore-wrapped).
 */
class KeystoreIdentityManager(private val context: Context) {

    companion object {
        private const val ANDROID_KEYSTORE = "AndroidKeyStore"
        private const val MTLS_KEY_ALIAS_LEGACY = "ozma_mtls_p256"
        private const val MTLS_KEY_ALIAS_ALT = "ozma_mtls_p256_alt"
        private val MTLS_KEY_ALIASES = setOf(MTLS_KEY_ALIAS_LEGACY, MTLS_KEY_ALIAS_ALT)
        private const val WG_WRAP_ALIAS = "ozma_wg_wrap_aes"
        private const val WG_NATIVE_ALIAS = "ozma_wg_x25519"
        private const val PREFS_NAME = "ozma_identity_prefs"
        private const val PREF_MTLS_CERT_PEM = "mtls_cert_pem"
        private const val PREF_MTLS_CA_CERT_PEM = "mtls_ca_cert_pem"
        private const val PREF_MTLS_CERT_SERIAL = "mtls_cert_serial"
        private const val PREF_MTLS_CERT_EXPIRES_AT = "mtls_cert_expires_at"
        private const val PREF_MTLS_KEY_ALIAS = "mtls_key_alias"
        private const val PREF_WG_PUB = "wg_public_key"
        private const val PREF_WG_PRIV_ENC = "wg_priv_encrypted"
        private const val PREF_WG_PRIV_IV = "wg_priv_iv"
        private const val PREF_WG_NATIVE = "wg_native_keystore"
        private const val PREF_BACKING_TIER = "mtls_backing_tier"
        private const val GCM_TAG_BITS = 128
        private val RENEWAL_LOCK = Any()
    }

    private val prefs by lazy {
        context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
    }

    /**
     * Generates (or replaces) the P-256 mTLS keypair in `AndroidKeyStore` with the given
     * [attestationChallenge] and returns the public key + Key Attestation certificate chain.
     */
    fun generateMtlsKeypair(attestationChallenge: ByteArray): MtlsIdentity {
        val alias = activeMtlsKeyAlias()
        val (keyPair, tier) = generateP256InKeystore(alias, attestationChallenge)
        val keyStore = KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }
        val chain = keyStore.getCertificateChain(alias)
            ?.map { Base64.encodeToString(it.encoded, Base64.NO_WRAP) }
            ?: emptyList()

        prefs.edit()
            .putString(PREF_MTLS_KEY_ALIAS, alias)
            .putString(PREF_BACKING_TIER, tier.wireValue)
            .commit()
        deleteMtlsKey(otherMtlsKeyAlias(alias))

        return MtlsIdentity(
            publicKeyDerBase64 = Base64.encodeToString(keyPair.public.encoded, Base64.NO_WRAP),
            attestationChainBase64 = chain,
            backingTier = tier,
        )
    }

    private fun generateP256InKeystore(
        alias: String,
        challenge: ByteArray?,
    ): Pair<KeyPair, KeyBackingTier> {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            try {
                val kp = buildAndGenerateP256(alias, challenge, strongBox = true)
                return kp to resolveBackingTier(kp.private, KeyBackingTier.STRONGBOX)
            } catch (_: StrongBoxUnavailableException) {
                // Fall back to TEE-backed Keystore.
            } catch (_: Exception) {
                // Some devices throw ProviderException instead of StrongBoxUnavailableException.
            }
        }
        val kp = buildAndGenerateP256(alias, challenge, strongBox = false)
        return kp to resolveBackingTier(kp.private, KeyBackingTier.TEE)
    }

    private fun buildAndGenerateP256(
        alias: String,
        challenge: ByteArray?,
        strongBox: Boolean,
    ): KeyPair {
        val generator = KeyPairGenerator.getInstance(KeyProperties.KEY_ALGORITHM_EC, ANDROID_KEYSTORE)
        val builder = KeyGenParameterSpec.Builder(
            alias,
            KeyProperties.PURPOSE_SIGN or KeyProperties.PURPOSE_VERIFY,
        )
            .setAlgorithmParameterSpec(ECGenParameterSpec("secp256r1"))
            .setDigests(KeyProperties.DIGEST_SHA256, KeyProperties.DIGEST_SHA384)

        if (challenge != null) {
            builder.setAttestationChallenge(challenge)
        }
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

    fun storeSignedMtlsCertificatePem(
        certPem: String,
        caCertPem: String? = null,
        certSerial: String? = null,
        expiresAtEpochMs: Long? = null,
    ) {
        val certificate = parsePemCertificate(certPem)
        val editor = prefs.edit()
            .putString(PREF_MTLS_CERT_PEM, certPem)
            .putString(
                PREF_MTLS_CERT_SERIAL,
                certSerial?.trim()?.takeIf { it.isNotEmpty() }
                    ?: certificate.serialNumber.toString(16),
            )
            .putLong(
                PREF_MTLS_CERT_EXPIRES_AT,
                expiresAtEpochMs ?: certificate.notAfter.time,
            )
        if (!caCertPem.isNullOrBlank()) {
            editor.putString(PREF_MTLS_CA_CERT_PEM, caCertPem)
        }
        editor.commit()
    }

    /**
     * Generates the replacement key and CSR for a renewal, leaving the current
     * key/certificate untouched. Pair with [completeMtlsRenewal] on success or
     * [abortMtlsRenewal] on failure.
     */
    fun beginMtlsRenewal(): PendingMtlsRenewal = synchronized(RENEWAL_LOCK) {
        val oldAlias = activeMtlsKeyAlias()
        val keyStore = KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }
        val oldPrivateKey = keyStore.getKey(oldAlias, null) as? PrivateKey
            ?: throw IllegalStateException("current mTLS private key is missing")
        val oldCertificate = loadMtlsCertificate()
            ?: throw IllegalStateException("current mTLS certificate is missing")
        val identity = RenewalProof.parseIdentity(oldCertificate)
        val newAlias = otherMtlsKeyAlias(oldAlias)

        deleteMtlsKey(newAlias)
        try {
            val (newKeyPair, newTier) = generateP256InKeystore(newAlias, challenge = null)
            val csrPem = Pkcs10Csr.generatePem(
                publicKey = newKeyPair.public,
                subjectCommonName = identity.commonName,
                signer = newKeyPair.private,
            )
            PendingMtlsRenewal(
                csrPem = csrPem,
                newKeyAlias = newAlias,
                oldKeyAlias = oldAlias,
                oldPrivateKey = oldPrivateKey,
                oldCertificate = oldCertificate,
                identity = identity,
                newPublicKey = newKeyPair.public,
                newSpkiSha256 = RenewalProof.sha256Hex(newKeyPair.public.encoded),
                newBackingTier = newTier,
            )
        } catch (e: Exception) {
            deleteMtlsKey(newAlias)
            throw e
        }
    }

    /**
     * Parses the new certificate/CA pair, verifies it matches the CSR key, and
     * atomically switches the active alias and stored certificate. Only after
     * that commit is the old key deleted.
     */
    fun completeMtlsRenewal(
        pending: PendingMtlsRenewal,
        certPem: String,
        caCertPem: String,
    ): X509Certificate = synchronized(RENEWAL_LOCK) {
        val certificate = parsePemCertificate(certPem)
        val caCertificate = parsePemCertificate(caCertPem)
        if (!certificate.publicKey.encoded.contentEquals(pending.newPublicKey.encoded)) {
            throw IllegalStateException("renewal response certificate does not match the CSR key")
        }
        if (caCertificate.basicConstraints < 0) {
            throw IllegalStateException("renewal response CA certificate is not a CA")
        }
        try {
            certificate.verify(caCertificate.publicKey)
        } catch (e: Exception) {
            throw IllegalStateException(
                "renewal response certificate is not signed by the returned CA",
                e,
            )
        }
        val currentCertificate = loadMtlsCertificate()
            ?: throw IllegalStateException("current mTLS certificate is missing")
        if (activeMtlsKeyAlias() != pending.oldKeyAlias ||
            !currentCertificate.encoded.contentEquals(pending.oldCertificate.encoded)
        ) {
            throw IllegalStateException("renewal was superseded by another identity change")
        }

        val keyStore = KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }
        if (!keyStore.containsAlias(pending.newKeyAlias)) {
            throw IllegalStateException("renewal key alias is missing")
        }

        val committed = prefs.edit()
            .putString(PREF_MTLS_CERT_PEM, certPem)
            .putString(PREF_MTLS_CA_CERT_PEM, caCertPem)
            .putString(PREF_MTLS_CERT_SERIAL, certificate.serialNumber.toString(16))
            .putLong(PREF_MTLS_CERT_EXPIRES_AT, certificate.notAfter.time)
            .putString(PREF_MTLS_KEY_ALIAS, pending.newKeyAlias)
            .putString(PREF_BACKING_TIER, pending.newBackingTier.wireValue)
            .commit()
        if (!committed) {
            throw IllegalStateException("failed to persist renewed mTLS identity")
        }

        runCatching { keyStore.deleteEntry(pending.oldKeyAlias) }
        certificate
    }

    fun abortMtlsRenewal(pending: PendingMtlsRenewal) {
        synchronized(RENEWAL_LOCK) {
            if (pending.newKeyAlias != activeMtlsKeyAlias()) {
                deleteMtlsKey(pending.newKeyAlias)
            }
        }
    }

    /** Clears stored certificates, wrapped keys, and AndroidKeyStore aliases. */
    fun resetIdentity() {
        prefs.edit().clear().apply()
        runCatching {
            val keyStore = KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }
            (MTLS_KEY_ALIASES + WG_WRAP_ALIAS + WG_NATIVE_ALIAS).forEach { alias ->
                if (keyStore.containsAlias(alias)) {
                    keyStore.deleteEntry(alias)
                }
            }
        }
    }

    fun loadMtlsPrivateKey(): PrivateKey? {
        val keyStore = KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }
        return keyStore.getKey(activeMtlsKeyAlias(), null) as? PrivateKey
    }

    fun loadMtlsCertificate(): X509Certificate? {
        val pem = prefs.getString(PREF_MTLS_CERT_PEM, null) ?: return null
        return parsePemCertificate(pem)
    }

    /** Serial recorded from the controller enrollment/renewal response. */
    fun getRecordedCertificateSerial(): String? =
        prefs.getString(PREF_MTLS_CERT_SERIAL, null)?.takeIf { it.isNotBlank() }

    /** Expiry recorded from the controller enrollment/renewal response. */
    fun getRecordedCertificateExpiryEpochMs(): Long? =
        if (prefs.contains(PREF_MTLS_CERT_EXPIRES_AT)) {
            prefs.getLong(PREF_MTLS_CERT_EXPIRES_AT, 0L).takeIf { it > 0L }
        } else {
            null
        }

    /** Leaf followed by the controller's Mobile Client CA, when persisted. */
    fun loadMtlsCertificateChain(): Array<X509Certificate>? {
        val leaf = loadMtlsCertificate() ?: return null
        val caPem = prefs.getString(PREF_MTLS_CA_CERT_PEM, null) ?: return arrayOf(leaf)
        val ca = runCatching { parsePemCertificate(caPem) }.getOrNull()
        return if (ca != null && !ca.encoded.contentEquals(leaf.encoded)) {
            arrayOf(leaf, ca)
        } else {
            arrayOf(leaf)
        }
    }

    private fun activeMtlsKeyAlias(): String {
        val recorded = prefs.getString(PREF_MTLS_KEY_ALIAS, null)
        return if (recorded in MTLS_KEY_ALIASES) recorded!! else MTLS_KEY_ALIAS_LEGACY
    }

    private fun otherMtlsKeyAlias(active: String): String =
        if (active == MTLS_KEY_ALIAS_LEGACY) MTLS_KEY_ALIAS_ALT else MTLS_KEY_ALIAS_LEGACY

    private fun deleteMtlsKey(alias: String) {
        runCatching {
            val keyStore = KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }
            if (keyStore.containsAlias(alias)) {
                keyStore.deleteEntry(alias)
            }
        }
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
