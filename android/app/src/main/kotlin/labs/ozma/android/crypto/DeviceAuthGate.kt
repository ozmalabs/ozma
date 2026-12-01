package labs.ozma.android.crypto

import android.content.Context
import androidx.biometric.BiometricManager
import androidx.biometric.BiometricManager.Authenticators.BIOMETRIC_STRONG
import androidx.biometric.BiometricManager.Authenticators.DEVICE_CREDENTIAL
import androidx.biometric.BiometricPrompt
import androidx.core.content.ContextCompat
import androidx.fragment.app.FragmentActivity

/**
 * Wraps AndroidX [BiometricManager] and [BiometricPrompt] to gate sensitive
 * actions (such as bringing up the WireGuard mesh tunnel) behind strong
 * biometric or device credential authentication.
 */
object DeviceAuthGate {

    private const val ALLOWED_AUTHENTICATORS = BIOMETRIC_STRONG or DEVICE_CREDENTIAL

    fun canAuthenticate(context: Context): Int =
        BiometricManager.from(context).canAuthenticate(ALLOWED_AUTHENTICATORS)

    fun isDeviceAuthAvailable(context: Context): Boolean =
        canAuthenticate(context) == BiometricManager.BIOMETRIC_SUCCESS

    /**
     * Prompts the user for biometric or device credential authentication when
     * [requireDeviceAuth] is enabled (or when device auth is optional and
     * available). When [requireDeviceAuth] is false and no credential is
     * enrolled (`BIOMETRIC_ERROR_NONE_ENROLLED` / no lock screen), this
     * gracefully invokes [onSuccess].
     */
    fun authenticateIfConfigured(
        activity: FragmentActivity,
        title: String,
        subtitle: String,
        requireDeviceAuth: Boolean = false,
        onSuccess: () -> Unit,
        onError: (String) -> Unit,
    ) {
        if (!requireDeviceAuth) {
            onSuccess()
            return
        }

        when (val status = canAuthenticate(activity)) {
            BiometricManager.BIOMETRIC_SUCCESS -> {
                val executor = ContextCompat.getMainExecutor(activity)
                val callback = object : BiometricPrompt.AuthenticationCallback() {
                    override fun onAuthenticationSucceeded(result: BiometricPrompt.AuthenticationResult) {
                        super.onAuthenticationSucceeded(result)
                        onSuccess()
                    }

                    override fun onAuthenticationError(errorCode: Int, errString: CharSequence) {
                        super.onAuthenticationError(errorCode, errString)
                        onError(errString.toString())
                    }
                }
                val promptInfo = BiometricPrompt.PromptInfo.Builder()
                    .setTitle(title)
                    .setSubtitle(subtitle)
                    .setAllowedAuthenticators(ALLOWED_AUTHENTICATORS)
                    .build()
                BiometricPrompt(activity, executor, callback).authenticate(promptInfo)
            }

            BiometricManager.BIOMETRIC_ERROR_NONE_ENROLLED -> {
                onError("No biometric or device lock screen credential is enrolled on this device.")
            }

            BiometricManager.BIOMETRIC_ERROR_NO_HARDWARE,
            BiometricManager.BIOMETRIC_ERROR_HW_UNAVAILABLE -> {
                onError("Device authentication hardware is unavailable.")
            }

            else -> {
                onError("Device authentication is unavailable (code $status).")
            }
        }
    }
}
