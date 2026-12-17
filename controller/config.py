# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
from dataclasses import dataclass, field
import json
import os

from api_origin import parse_https_origin


def parse_ice_servers(raw: str) -> list[dict]:
    """Parse ``OZMA_WEBRTC_ICE_SERVERS`` into browser ``iceServers`` entries.

    The value is a JSON array such as
    ``[{"urls": "stun:stun.example.org:3478"}]`` or a TURN entry with
    ``username``/``credential``. Empty means no configured servers (the
    historical ``iceServers: []`` behavior). Malformed values raise
    ``ValueError`` at startup rather than silently producing a broken browser
    connection.
    """
    text = (raw or "").strip()
    if not text:
        return []
    try:
        parsed = json.loads(text)
    except json.JSONDecodeError as error:
        raise ValueError(f"OZMA_WEBRTC_ICE_SERVERS is not valid JSON: {error}")
    if not isinstance(parsed, list):
        raise ValueError("OZMA_WEBRTC_ICE_SERVERS must be a JSON array")
    servers: list[dict] = []
    for index, entry in enumerate(parsed):
        if not isinstance(entry, dict) or "urls" not in entry:
            raise ValueError(
                f"OZMA_WEBRTC_ICE_SERVERS[{index}] must be an object with `urls`"
            )
        urls = entry["urls"]
        values = urls if isinstance(urls, list) else [urls]
        if not values or not all(
            isinstance(value, str) and value.strip() for value in values
        ):
            raise ValueError(
                f"OZMA_WEBRTC_ICE_SERVERS[{index}].urls must be a non-empty string or list"
            )
        for value in values:
            scheme = value.strip().split(":", 1)[0].lower()
            if scheme not in ("stun", "stuns", "turn", "turns"):
                raise ValueError(
                    f"OZMA_WEBRTC_ICE_SERVERS[{index}] has unsupported URL "
                    f"scheme `{scheme}`"
                )
        server = {"urls": urls if isinstance(urls, list) else urls.strip()}
        for key in ("username", "credential"):
            if key in entry:
                if not isinstance(entry[key], str) or not entry[key]:
                    raise ValueError(
                        f"OZMA_WEBRTC_ICE_SERVERS[{index}].{key} must be a non-empty string"
                    )
                server[key] = entry[key]
        if ("username" in server) != ("credential" in server):
            raise ValueError(
                f"OZMA_WEBRTC_ICE_SERVERS[{index}] requires both username and credential"
            )
        servers.append(server)
    return servers


@dataclass
class Config:
    # API server
    api_host: str = "0.0.0.0"
    api_port: int = 7380
    # Optional HTTPS reverse-proxy origin advertised to discovered controllers.
    api_public_origin: str = ""

    # Node communication
    node_port: int = 7331
    # Bearer token forwarded to node HTTP APIs (snapshot/hints/metrics/control).
    # Empty keeps the previous unauthenticated behavior. Never log this value.
    # Per-node tokens from node_tokens.json / registration take precedence.
    node_api_token: str = ""
    # Persistent per-node token store (mode 0600). Empty uses
    # OZMA_NODE_TOKEN_STORE or <controller dir>/node_tokens.json.
    node_token_store: str = ""
    # Browser ICE servers for the dashboard/console WebRTC peers. JSON array,
    # for example [{"urls": "stun:stun.example.org:3478"}]. Empty preserves the
    # historical iceServers: [] behavior. TURN credentials are client-visible by
    # design; do not log this value.
    webrtc_ice_servers: str = ""
    # Native QUIC/TURN credential issuance. Comma-separated turn:/turns: URLs,
    # the coturn `static-auth-secret`, and the credential lifetime. The secret
    # is never returned by the API or logged.
    turn_servers: str = ""
    turn_secret: str = ""
    turn_secret_file: str = ""
    turn_previous_secret: str = ""
    turn_previous_secret_file: str = ""
    turn_realm: str = "ozma"
    turn_credential_profile: str = "hmac-sha1"
    turn_ttl_seconds: int = 3600
    # Controller X.509 mesh CA for QUIC tunnel identities. Disabled by default;
    # setting OZMA_MESH_CA_DIR enables it, or OZMA_MESH_CA_ENABLED=1 uses the
    # default controller state directory. The CA private key never leaves the
    # controller and is written 0600 inside a 0700 directory.
    mesh_ca_dir: str = ""
    mesh_ca_validity_days: int = 90
    mesh_ca_enabled: bool = False
    # Read-only supervisor status document URL, for example
    # http://127.0.0.1:9555/status. Empty disables the controller multi-VM view.
    # The controller never appends routes or probes the supervisor's children.
    supervisor_status_url: str = ""
    # Optional bearer token sent to the supervisor status URL. Never returned to
    # the browser or logged.
    supervisor_status_token: str = ""

    # mDNS
    mdns_service_type: str = "_ozma._udp.local."
    mdns_requery_interval: float = 15.0  # seconds — picks up late TXT records on busy hosts

    # Input capture
    # If None, controller will scan /dev/input for keyboard/mouse
    keyboard_device: str | None = None
    mouse_device: str | None = None
    # Only capture devices whose name starts with "ozma-virtual-" (test harness mode)
    virtual_only: bool = False

    # Audio routing (V0.3)
    audio_enabled: bool = True
    audio_output_sink: str = ""      # PW sink name; empty = use default
    audio_mic_source: str = ""       # PW source name; empty = use default
    audio_wireplumber: bool = False  # Use WirePlumber metadata mode (requires ozma-routing.lua)

    # Control surfaces
    controls_config: str = ""        # Path to controls.yaml; empty = built-in defaults only

    # Authentication
    # Off by default — enable with OZMA_AUTH=1 once the dashboard has a login flow.
    # When off, the API is open (same as before). When on, JWT required.
    auth_enabled: bool = False
    auth_password_hash: str = ""   # Argon2id hash; set via OZMA_AUTH_PASSWORD env

    # One-time explicit migration of legacy plaintext mesh private keys to
    # AES-256-GCM at-rest encryption.  Off by default; operators confirm the
    # upgrade by setting OZMA_CONTROLLER_ALLOW_PLAINTEXT_KEY_MIGRATION=1.
    allow_plaintext_key_migration: bool = False

    # Identity Provider — built-in OIDC/social login.  Requires auth_enabled.
    idp_enabled: bool = False

    # Hardware front panel — I2C OLED + GPIO buttons on appliance builds
    front_panel_enabled: bool = False

    # A/B partition update manager — only meaningful on bare-metal appliances
    update_manager_enabled: bool = False

    # Live transcription via Whisper.cpp
    transcription_enabled: bool = False
    transcription_source: str = ""   # PipeWire source name; empty = default mic

    # SSH bastion — terminal access to mesh nodes via SSH
    ssh_bastion_enabled: bool = False
    ssh_bastion_port: int = 2222

    # Vaultwarden — self-hosted password manager (requires Docker)
    vaultwarden_enabled: bool = False
    vaultwarden_data_dir: str = ""   # abs path; empty → ./vaultwarden-data
    vaultwarden_port: int = 8222
    vaultwarden_admin_token: str = ""  # auto-generated if empty

    # Network backend integration (MikroTik / UniFi / Omada)
    network_backend: str = ""                  # "mikrotik" | "unifi" | "omada" | ""
    network_backend_host: str = ""
    network_backend_username: str = ""
    network_backend_password: str = ""
    network_backend_site: str = "default"
    network_unifi_api_key: str = ""
    network_mikrotik_transport: str = "auto"   # "auto" | "api" | "ssh"

    # Logging
    debug: bool = False

    @classmethod
    def from_env(cls) -> "Config":
        return cls(
            api_host=os.environ.get("OZMA_API_HOST", "0.0.0.0"),
            api_port=int(os.environ.get("OZMA_API_PORT", "7380")),
            api_public_origin=(
                parse_https_origin(os.environ["OZMA_API_PUBLIC_ORIGIN"])
                if os.environ.get("OZMA_API_PUBLIC_ORIGIN", "").strip()
                else ""
            ),
            node_port=int(os.environ.get("OZMA_NODE_PORT", "7331")),
            node_api_token=os.environ.get("OZMA_NODE_API_TOKEN", ""),
            node_token_store=os.environ.get("OZMA_NODE_TOKEN_STORE", ""),
            webrtc_ice_servers=os.environ.get("OZMA_WEBRTC_ICE_SERVERS", ""),
            turn_servers=os.environ.get("OZMA_TURN_SERVERS", ""),
            turn_secret=os.environ.get("OZMA_TURN_SECRET", ""),
            turn_secret_file=os.environ.get("OZMA_TURN_SECRET_FILE", ""),
            turn_previous_secret=os.environ.get("OZMA_TURN_PREVIOUS_SECRET", ""),
            turn_previous_secret_file=os.environ.get(
                "OZMA_TURN_PREVIOUS_SECRET_FILE", ""
            ),
            turn_realm=os.environ.get("OZMA_TURN_REALM", "ozma"),
            turn_credential_profile=os.environ.get(
                "OZMA_TURN_CREDENTIAL_PROFILE", "hmac-sha1"
            ),
            turn_ttl_seconds=int(os.environ.get("OZMA_TURN_TTL_SECONDS", "3600")),
            mesh_ca_dir=os.environ.get("OZMA_MESH_CA_DIR", ""),
            mesh_ca_validity_days=int(os.environ.get("OZMA_MESH_CA_VALIDITY_DAYS", "90")),
            mesh_ca_enabled=(
                os.environ.get("OZMA_MESH_CA_ENABLED", "").lower() in ("1", "true", "yes", "on")
                if os.environ.get("OZMA_MESH_CA_ENABLED") is not None
                else bool(os.environ.get("OZMA_MESH_CA_DIR", "").strip())
            ),
            supervisor_status_url=os.environ.get("OZMA_SUPERVISOR_STATUS_URL", ""),
            supervisor_status_token=os.environ.get("OZMA_SUPERVISOR_STATUS_TOKEN", ""),
            keyboard_device=os.environ.get("OZMA_KBD_DEVICE"),
            mouse_device=os.environ.get("OZMA_MOUSE_DEVICE"),
            virtual_only=os.environ.get("OZMA_VIRTUAL_ONLY", "").lower() in ("1", "true", "yes"),
            debug=os.environ.get("OZMA_DEBUG", "").lower() in ("1", "true", "yes"),
            audio_enabled=os.environ.get("OZMA_AUDIO", "1").lower() not in ("0", "false", "no"),
            audio_output_sink=os.environ.get("OZMA_AUDIO_OUTPUT", ""),
            audio_mic_source=os.environ.get("OZMA_AUDIO_MIC", ""),
            audio_wireplumber=os.environ.get("OZMA_AUDIO_WIREPLUMBER", "").lower() in ("1", "true", "yes"),
            controls_config=os.environ.get("OZMA_CONTROLS_CONFIG", ""),
            auth_enabled=os.environ.get("OZMA_AUTH", "0").lower() in ("1", "true", "yes"),
            auth_password_hash=os.environ.get("OZMA_AUTH_PASSWORD_HASH", ""),
            allow_plaintext_key_migration=(
                os.environ.get("OZMA_CONTROLLER_ALLOW_PLAINTEXT_KEY_MIGRATION", "")
                .lower() in ("1", "true", "yes")
            ),
            idp_enabled=os.environ.get("OZMA_IDP", "0").lower() in ("1", "true", "yes"),
            front_panel_enabled=os.environ.get("OZMA_FRONT_PANEL", "0").lower() in ("1", "true", "yes"),
            update_manager_enabled=os.environ.get("OZMA_UPDATE_MANAGER", "0").lower() in ("1", "true", "yes"),
            transcription_enabled=os.environ.get("OZMA_TRANSCRIPTION", "0").lower() in ("1", "true", "yes"),
            transcription_source=os.environ.get("OZMA_TRANSCRIPTION_SOURCE", ""),
            ssh_bastion_enabled=os.environ.get("OZMA_SSH_BASTION", "0").lower() in ("1", "true", "yes"),
            ssh_bastion_port=int(os.environ.get("OZMA_SSH_BASTION_PORT", "2222")),
            vaultwarden_enabled=os.environ.get("OZMA_VAULTWARDEN", "0").lower() in ("1", "true", "yes"),
            vaultwarden_data_dir=os.environ.get("OZMA_VAULTWARDEN_DATA", ""),
            vaultwarden_port=int(os.environ.get("OZMA_VAULTWARDEN_PORT", "8222")),
            vaultwarden_admin_token=os.environ.get("OZMA_VAULTWARDEN_ADMIN_TOKEN", ""),
            network_backend=os.environ.get("OZMA_NETWORK_BACKEND", ""),
            network_backend_host=os.environ.get("OZMA_NETWORK_HOST", ""),
            network_backend_username=os.environ.get("OZMA_NETWORK_USERNAME", ""),
            network_backend_password=os.environ.get("OZMA_NETWORK_PASSWORD", ""),
            network_backend_site=os.environ.get("OZMA_NETWORK_SITE", "default"),
            network_unifi_api_key=os.environ.get("OZMA_UNIFI_API_KEY", ""),
            network_mikrotik_transport=os.environ.get("OZMA_MIKROTIK_TRANSPORT", "auto"),
        )
