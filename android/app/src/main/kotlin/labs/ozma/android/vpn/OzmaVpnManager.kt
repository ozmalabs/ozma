package labs.ozma.android.vpn

import android.content.Context
import android.content.Intent
import android.net.VpnService
import com.wireguard.android.backend.GoBackend
import com.wireguard.android.backend.Tunnel
import com.wireguard.config.Config
import java.io.ByteArrayInputStream

data class WireGuardTunnelConfig(
    val assignedAddressCidr: String,
    val privateKeyBase64: String,
    val controllerPublicKeyBase64: String,
    val controllerEndpoint: String,
    val allowedIps: List<String> = DEFAULT_MESH_ALLOWED_IPS,
    val dnsServers: List<String> = emptyList(),
    val persistentKeepaliveSeconds: Int = 25,
) {
    companion object {
        val DEFAULT_MESH_ALLOWED_IPS = listOf(
            "10.200.0.0/16",
            "10.201.0.0/16",
            "10.202.0.0/16",
            "10.203.0.0/16",
        )
    }
}

/**
 * Manages the WireGuard split-tunnel (`10.202.0.0/16` client subnet) via `GoBackend`.
 */
class OzmaVpnManager(private val context: Context) {

    private val backend: GoBackend by lazy { GoBackend(context.applicationContext) }

    private val tunnel = object : Tunnel {
        override fun getName(): String = "ozma0"
        override fun onStateChange(newState: Tunnel.State) {
            currentState = newState
        }
    }

    @Volatile
    var currentState: Tunnel.State = Tunnel.State.DOWN
        private set

    fun prepareVpnIntent(): Intent? = VpnService.prepare(context)

    fun startTunnel(tunnelConfig: WireGuardTunnelConfig): Tunnel.State {
        val wgQuick = buildWgQuickConfig(tunnelConfig)
        val parsed = Config.parse(ByteArrayInputStream(wgQuick.toByteArray(Charsets.UTF_8)))
        currentState = backend.setState(tunnel, Tunnel.State.UP, parsed)
        return currentState
    }

    fun stopTunnel(): Tunnel.State {
        currentState = backend.setState(tunnel, Tunnel.State.DOWN, null)
        return currentState
    }

    fun refreshState(): Tunnel.State {
        currentState = backend.getState(tunnel)
        return currentState
    }

    companion object {
        /**
         * Formats a WireGuard `wg-quick` configuration string with split-tunnel `AllowedIPs`
         * so non-mesh internet traffic stays off the WireGuard tunnel.
         */
        fun buildWgQuickConfig(cfg: WireGuardTunnelConfig): String {
            val allowed = cfg.allowedIps.ifEmpty { WireGuardTunnelConfig.DEFAULT_MESH_ALLOWED_IPS }
            return buildString {
                appendLine("[Interface]")
                appendLine("PrivateKey = ${cfg.privateKeyBase64}")
                appendLine("Address = ${cfg.assignedAddressCidr}")
                if (cfg.dnsServers.isNotEmpty()) {
                    appendLine("DNS = ${cfg.dnsServers.joinToString(", ")}")
                }
                appendLine()
                appendLine("[Peer]")
                appendLine("PublicKey = ${cfg.controllerPublicKeyBase64}")
                appendLine("Endpoint = ${cfg.controllerEndpoint}")
                appendLine("AllowedIPs = ${allowed.joinToString(", ")}")
                appendLine("PersistentKeepalive = ${cfg.persistentKeepaliveSeconds}")
            }
        }
    }
}
