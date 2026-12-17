#!/usr/bin/env python3
"""Exercise a live Jellyfin Web ApiClient against the Ozma compatibility API.

Requires Jellyfin Media Player to be open on an item detail page, remote
debugging enabled, and a fresh authorized direct-play offer for that item.
This verifies the client's catalog, PlaybackInfo, and ranged stream calls; it
does not exercise the client's visible Play button or native player.
"""

from __future__ import annotations

import argparse
import json
import re
import urllib.request

try:
    import websocket
except ImportError as exc:
    raise SystemExit("Install websocket-client to use this qualification script.") from exc


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--debugging-port", type=int, default=18766)
    args = parser.parse_args()
    if not 1 <= args.debugging_port <= 65535:
        raise SystemExit("The remote debugging port is outside the valid range.")

    endpoint = f"http://127.0.0.1:{args.debugging_port}/json/list"
    try:
        with urllib.request.urlopen(endpoint, timeout=3) as response:
            targets = json.load(response)
    except OSError as exc:
        raise SystemExit(f"Jellyfin Media Player debugging endpoint is unavailable: {exc}") from exc
    page = next((target for target in targets if target.get("type") == "page"), None)
    if page is None:
        raise SystemExit("No Jellyfin Media Player page is available over CDP.")

    match = re.search(r"(?:[?&])id=([0-9a-fA-F-]{36})(?:&|$)", page.get("url", ""))
    if match is None:
        raise SystemExit("Open a Jellyfin item details page before qualifying playback APIs.")
    item_id = match.group(1)
    expression = f"""(async()=>{{
      if (!window.ApiClient) throw new Error('Jellyfin ApiClient is unavailable');
      const userId = ApiClient.getCurrentUserId();
      const item = await ApiClient.getItem(userId, {json.dumps(item_id)});
      if (!item.CanPlay || item.MediaSourceCount < 1) {{
        throw new Error('The selected item has no fresh authorized playable offer');
      }}
      if (!window.NativeShell?.AppHost?.getDeviceProfile) {{
        throw new Error('Jellyfin Media Player device-profile provider is unavailable');
      }}
      const profile = await Promise.resolve(
        NativeShell.AppHost.getDeviceProfile(item, {{}})
      );
      const info = await ApiClient.getPlaybackInfo({json.dumps(item_id)}, {{
        UserId:userId, EnableDirectPlay:true, EnableDirectStream:false,
        AllowVideoStreamCopy:false, AllowAudioStreamCopy:false
      }}, profile);
      if (!Array.isArray(info.MediaSources) || info.MediaSources.length !== 1) {{
        throw new Error('PlaybackInfo did not return one direct-play source');
      }}
      const source = info.MediaSources[0];
      if (!source.DirectStreamUrl || source.SupportsDirectPlay !== true) {{
        throw new Error('PlaybackInfo returned no direct-play URL');
      }}
      if (source.StreamUrl !== source.DirectStreamUrl) {{
        throw new Error('PlaybackInfo did not expose the stream URL to the playback manager');
      }}
      try {{
        const response = await fetch(source.DirectStreamUrl, {{headers:{{Range:'bytes=0-1023'}}}});
        const bytes = await response.arrayBuffer();
        return JSON.stringify({{
          client:ApiClient.appName(), clientVersion:ApiClient.appVersion(),
          itemCanPlay:item.CanPlay, mediaSourceCount:info.MediaSources.length,
          videoProfileCount:(profile.DirectPlayProfiles||[]).filter(p=>p.Type==='Video').length,
          videoProfileHasExplicitContainer:(profile.DirectPlayProfiles||[]).some(
            p=>p.Type==='Video'&&!!p.Container
          ), codecProfileCount:(profile.CodecProfiles||[]).length,
          nativeVideoPlayerPluginLoaded:typeof window._mpvVideoPlayer==='function',
          container:source.Container, rangeStatus:response.status,
          streamUrlMatchesDirect:true,
          contentRange:response.headers.get('content-range'),
          contentType:response.headers.get('content-type'), bytes:bytes.byteLength,
          playbackSessionStopped:true
        }});
      }} finally {{
        await ApiClient.reportPlaybackStopped({{
          ItemId:{json.dumps(item_id)}, PlaySessionId:info.PlaySessionId,
          PositionTicks:0, IsPaused:false
        }});
      }}
    }})().catch(async error=>{{
      if (error instanceof Response) return JSON.stringify({{httpStatus:error.status, detail:await error.text()}});
      return JSON.stringify({{error:String(error)}});
    }})"""

    try:
        client = websocket.create_connection(
            page["webSocketDebuggerUrl"], suppress_origin=True, timeout=15,
        )
    except (KeyError, OSError) as exc:
        raise SystemExit(f"Could not attach to the Jellyfin Media Player page: {exc}") from exc
    try:
        client.send(json.dumps({
            "id": 1,
            "method": "Runtime.evaluate",
            "params": {
                "expression": expression,
                "awaitPromise": True,
                "returnByValue": True,
            },
        }))
        while True:
            message = json.loads(client.recv())
            if message.get("id") == 1:
                break
    finally:
        client.close()

    result = message.get("result", {}).get("result", {})
    if result.get("type") == "object" and result.get("subtype") == "error":
        raise SystemExit(result.get("description", "Jellyfin API qualification failed."))
    value = result.get("value")
    if not isinstance(value, str):
        raise SystemExit("The Jellyfin API qualification returned no result.")
    try:
        report = json.loads(value)
    except json.JSONDecodeError as exc:
        raise SystemExit("The Jellyfin API qualification returned malformed data.") from exc
    if report.get("error") or report.get("httpStatus"):
        raise SystemExit(json.dumps(report, sort_keys=True))
    if (
        report.get("rangeStatus") != 206
        or report.get("bytes") != 1024
        or not isinstance(report.get("contentRange"), str)
        or not report["contentRange"].startswith("bytes 0-1023/")
        or report.get("videoProfileCount", 0) < 1
        or report.get("playbackSessionStopped") is not True
    ):
        raise SystemExit("The Jellyfin API client did not receive the expected byte range: "
                         + json.dumps(report, sort_keys=True))
    print(json.dumps(report, indent=2, sort_keys=True))
    print("Jellyfin ApiClient catalog, PlaybackInfo, and ranged stream calls passed.")
    print("The visible Play flow and native player are not exercised by this script.")


if __name__ == "__main__":
    main()
