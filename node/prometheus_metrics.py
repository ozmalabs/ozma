# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""
Prometheus metrics aggregator for ozma nodes.

Collects metrics from every node subsystem and renders them in
Prometheus exposition format at /metrics. This is the single endpoint
that Prometheus scrapes to get everything about a node:

  System:       CPU, memory, disk, network, WiFi, temperature, load, uptime
  Connection:   controller RTT, packet loss, jitter, relay status, HID rate
  USB:          gadget state, current/voltage/power, PD negotiation
  Capture:      video pipeline state, fps, bitrate (when active)
  Audio:        UAC2 gadget status, sample rate, bridge state
  Power:        target machine power state (LED sense)
  RGB:          LED count, current color, effect
  Sensors:      expansion I2C sensors (temp, humidity, CO2, PM2.5, vibration)
  Phone:        USB phone endpoint connection, audio bridge

Every metric is labelled with node={name} for multi-node scraping.
"""

from __future__ import annotations

from typing import Any

from ozmalib.metrics import (
    _c,
    _g,
    _info,
    collect_connection_metrics,
    collect_displays,
)


def collect_all(node_name: str,
                connect_client: Any = None,
                self_manager: Any = None,
                current_sensor: Any = None,
                pd_controller: Any = None,
                power_controller: Any = None,
                rgb_controller: Any = None,
                capture: Any = None,
                audio_gadget: Any = None,
                phone_endpoint: Any = None,
                expansion_sensors: Any = None,
                serial_capture: Any = None) -> str:
    """
    Collect all metrics from every subsystem and return Prometheus text.

    Each subsystem is optional — if the manager is None, those metrics
    are simply omitted. This means soft nodes emit system + connection
    metrics, hardware nodes emit everything.
    """
    lb = f'node="{node_name}"'
    lines: list[str] = []

    # ── Connection state (from connect_client) ─────────────────────────
    if connect_client:
        lines.append(collect_connection_metrics(connect_client, lb))

    # ── System resources (from self_manager) ───────────────────────────
    if self_manager:
        r = self_manager.get_report()

        # CPU
        lines.append(_g("ozma_node_cpu_usage_percent", "CPU usage percentage", f"{r.cpu_usage_pct:.1f}", lb))
        lines.append(_g("ozma_node_cpu_temperature_celsius", "CPU temperature", f"{r.cpu_temp_c:.1f}", lb))
        lines.append(_g("ozma_node_cpu_cores", "CPU core count", r.cpu_count, lb))

        # Load
        lines.append(_g("ozma_node_load_1m", "1-minute load average", f"{r.load_avg[0]:.2f}", lb))
        lines.append(_g("ozma_node_load_5m", "5-minute load average", f"{r.load_avg[1]:.2f}", lb))
        lines.append(_g("ozma_node_load_15m", "15-minute load average", f"{r.load_avg[2]:.2f}", lb))

        # Memory
        lines.append(_g("ozma_node_memory_total_bytes", "Total memory", int(r.mem_total_mb * 1048576), lb))
        lines.append(_g("ozma_node_memory_used_bytes", "Used memory", int(r.mem_used_mb * 1048576), lb))
        lines.append(_g("ozma_node_memory_usage_percent", "Memory usage percentage", f"{r.mem_pct:.1f}", lb))
        lines.append(_g("ozma_node_swap_used_bytes", "Swap used", int(r.swap_used_mb * 1048576), lb))

        # Storage (per mount)
        for vol in r.storage:
            mount = vol.get("mount", "/").replace("/", "_").strip("_") or "root"
            mlb = f'{lb},mount="{vol.get("mount", "/")}"'
            lines.append(_g("ozma_node_disk_total_bytes", "Disk total", int(vol.get("total_mb", 0) * 1048576), mlb))
            lines.append(_g("ozma_node_disk_used_bytes", "Disk used", int(vol.get("used_mb", 0) * 1048576), mlb))
            lines.append(_g("ozma_node_disk_usage_percent", "Disk usage percentage", f"{vol.get('pct', 0):.1f}", mlb))

        # Network
        if r.net_interface:
            nlb = f'{lb},interface="{r.net_interface}"'
            lines.append(_c("ozma_node_network_tx_bytes_total", "Network bytes transmitted", r.net_tx_bytes, nlb))
            lines.append(_c("ozma_node_network_rx_bytes_total", "Network bytes received", r.net_rx_bytes, nlb))
            lines.append(_c("ozma_node_network_tx_packets_total", "Network packets transmitted", r.net_tx_packets, nlb))
            lines.append(_c("ozma_node_network_rx_packets_total", "Network packets received", r.net_rx_packets, nlb))
            lines.append(_c("ozma_node_network_tx_errors_total", "Network transmit errors", r.net_tx_errors, nlb))
            lines.append(_c("ozma_node_network_rx_errors_total", "Network receive errors", r.net_rx_errors, nlb))
            lines.append(_c("ozma_node_network_tx_drops_total", "Network transmit drops", r.net_tx_drops, nlb))
            lines.append(_c("ozma_node_network_rx_drops_total", "Network receive drops", r.net_rx_drops, nlb))
            lines.append(_g("ozma_node_network_speed_mbps", "Link speed (Mbps)", r.net_speed_mbps, nlb))

        # WiFi
        if r.wifi_signal_dbm:
            wlb = f'{lb},ssid="{r.wifi_ssid}"'
            lines.append(_g("ozma_node_wifi_signal_dbm", "WiFi signal strength (dBm)", r.wifi_signal_dbm, wlb))
            lines.append(_g("ozma_node_wifi_noise_dbm", "WiFi noise floor (dBm)", r.wifi_noise_dbm, wlb))
            lines.append(_g("ozma_node_wifi_channel", "WiFi channel", r.wifi_channel, wlb))

        # USB gadget
        lines.append(_g("ozma_node_usb_gadget_connected", "USB gadget connected to target", int(r.usb_connected), lb))

        # Uptime
        lines.append(_c("ozma_node_uptime_seconds", "Node uptime (seconds)", f"{r.uptime_s:.0f}", lb))

    # ── USB current/voltage/power (from INA219/INA226) ─────────────────
    if current_sensor and current_sensor.available:
        reading = current_sensor.latest
        if reading:
            lines.append(_g("ozma_node_usb_current_ma", "USB output current (mA)", f"{reading.get('current_ma', 0):.1f}", lb))
            lines.append(_g("ozma_node_usb_voltage_v", "USB output voltage (V)", f"{reading.get('voltage_v', 0):.2f}", lb))
            lines.append(_g("ozma_node_usb_power_mw", "USB output power (mW)", f"{reading.get('power_mw', 0):.1f}", lb))

    # ── USB Power Delivery ─────────────────────────────────────────────
    if pd_controller and pd_controller.available:
        pd = pd_controller.state
        if pd:
            lines.append(_g("ozma_node_pd_voltage_v", "USB-PD negotiated voltage (V)", f"{pd.get('voltage_v', 0):.1f}", lb))
            lines.append(_g("ozma_node_pd_current_a", "USB-PD negotiated current (A)", f"{pd.get('current_a', 0):.1f}", lb))
            lines.append(_g("ozma_node_pd_power_w", "USB-PD power delivery (W)", f"{pd.get('power_w', 0):.1f}", lb))
            lines.append(_g("ozma_node_pd_connected", "USB-PD device connected", int(pd.get("role", "none") != "none"), lb))

    # ── Target machine power state ─────────────────────────────────────
    if power_controller and power_controller.available:
        powered = power_controller.is_powered
        lines.append(_g("ozma_node_target_powered", "Target machine power state (LED sense)", int(powered) if powered is not None else -1, lb))

    # ── RGB LEDs ───────────────────────────────────────────────────────
    if rgb_controller and rgb_controller.available:
        lines.append(_g("ozma_node_rgb_led_count", "Number of addressable LEDs", rgb_controller.led_count, lb))

    # ── Video capture pipeline ─────────────────────────────────────────
    if capture and capture.running:
        lines.append(_g("ozma_node_capture_active", "Video capture pipeline active", 1, lb))
        stats = getattr(capture, "stats", None)
        if stats:
            lines.append(_g("ozma_node_capture_fps", "Capture frame rate", f"{stats.get('fps', 0):.1f}", lb))
            lines.append(_g("ozma_node_capture_bitrate_kbps", "Capture bitrate (kbps)", stats.get("bitrate_kbps", 0), lb))
            lines.append(_c("ozma_node_capture_frames_total", "Total frames captured", stats.get("frames", 0), lb))
            lines.append(_c("ozma_node_capture_drops_total", "Dropped frames", stats.get("drops", 0), lb))
    elif capture:
        lines.append(_g("ozma_node_capture_active", "Video capture pipeline active", 0, lb))

    # ── Audio gadget (UAC2) ────────────────────────────────────────────
    if audio_gadget and audio_gadget.available:
        lines.append(_g("ozma_node_audio_gadget_active", "UAC2 audio gadget active", 1, lb))
        lines.append(_g("ozma_node_audio_sample_rate", "Audio sample rate (Hz)", audio_gadget.sample_rate or 0, lb))

    # ── Phone endpoint ─────────────────────────────────────────────────
    if phone_endpoint and phone_endpoint.connected:
        lines.append(_g("ozma_node_phone_connected", "Phone USB endpoint connected", 1, lb))
        lines.append(_g("ozma_node_phone_audio_bridged", "Phone audio bridge active", int(phone_endpoint.bridged), lb))
    elif phone_endpoint:
        lines.append(_g("ozma_node_phone_connected", "Phone USB endpoint connected", 0, lb))

    # ── Expansion sensors (I2C) ────────────────────────────────────────
    if expansion_sensors and expansion_sensors.available:
        for sensor_type, readings in expansion_sensors.latest_readings.items():
            for key, value in readings.items():
                if isinstance(value, (int, float)):
                    metric_name = f"ozma_node_sensor_{sensor_type}_{key}".replace("-", "_").replace(".", "_")
                    slb = f'{lb},sensor="{sensor_type}"'
                    unit = _sensor_unit(sensor_type, key)
                    lines.append(_g(metric_name, f"{sensor_type} {key} ({unit})", f"{value:.2f}", slb))

    # ── Serial console ─────────────────────────────────────────────────
    if serial_capture and serial_capture.connected:
        lines.append(_g("ozma_node_serial_connected", "Serial console connected", 1, lb))
    elif serial_capture:
        lines.append(_g("ozma_node_serial_connected", "Serial console connected", 0, lb))

    # ── Displays (DRM connectors + capture card input signal) ──────────
    lines.append(_collect_displays(lb))

    # Capture card input signal (what the target machine is outputting)
    if capture:
        cap_dev = getattr(capture, "device", None)
        if cap_dev:
            clb = f'{lb},device="{getattr(cap_dev, "path", "")}"'
            res = getattr(cap_dev, "current_resolution", None)
            if res:
                lines.append(_g("ozma_node_capture_input_width_pixels", "Capture input width", getattr(res, "width", 0), clb))
                lines.append(_g("ozma_node_capture_input_height_pixels", "Capture input height", getattr(res, "height", 0), clb))
                lines.append(_g("ozma_node_capture_input_fps", "Capture input frame rate", getattr(res, "fps", 0), clb))

    return "".join(lines)


def _collect_displays(lb: str) -> str:
    """Collect connected display info from DRM sysfs and EDID."""
    return collect_displays(lb, include_xrandr=False)


def _sensor_unit(sensor_type: str, key: str) -> str:
    """Human-readable unit for expansion sensor readings."""
    units = {
        "temperature": "°C", "humidity": "%RH", "pressure": "hPa",
        "co2": "ppm", "pm25": "µg/m³", "pm10": "µg/m³",
        "voc": "index", "x": "g", "y": "g", "z": "g",
    }
    return units.get(key, units.get(sensor_type, ""))
