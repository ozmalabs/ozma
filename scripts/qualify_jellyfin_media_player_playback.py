#!/usr/bin/env python3
"""Qualify visible playback in a running Jellyfin Media Player instance.

The client must be signed in on an item details page backed by a fresh,
authorized compatibility offer. This drives the visible Play action, checks
the native MPV player's state, optionally selects an embedded subtitle through
the visible track menu, tests seek/pause/resume, then stops and checks that no
session remains for the item. It qualifies a local client flow; it does not
qualify a deployed provider or physical receiver.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import sys
import threading
import time
import urllib.request
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, unquote, urlsplit

try:
    import websocket
except ImportError as exc:
    raise SystemExit("Install websocket-client to qualify Jellyfin Media Player.") from exc


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--debugging-port", type=int, default=18766)
    parser.add_argument("--subtitle-index", type=int)
    profile_mode = parser.add_mutually_exclusive_group()
    profile_mode.add_argument("--expect-incompatible-profile", action="store_true")
    profile_mode.add_argument(
        "--force-video-transcode", action="store_true",
        help="remove video direct-play profiles so the real client must request a transcode",
    )
    parser.add_argument(
        "--allow-html-player", action="store_true",
        help="also accept the client's HTML video player when native MPV is not selected",
    )
    parser.add_argument(
        "--bootstrap-mpv-extension", action="store_true",
        help="serve installed MPV extensions over loopback and load them before a page reload",
    )
    parser.add_argument(
        "--start-from-beginning", action="store_true",
        help="use the item's Replay action instead of resuming saved progress",
    )
    parser.add_argument(
        "--mpv-extension-dir", type=Path,
        default=Path("/usr/share/jellyfinmediaplayer/web-client/extension"),
        help="Jellyfin Media Player extension directory used with --bootstrap-mpv-extension",
    )
    parser.add_argument("--seek-seconds", type=float, default=8.0)
    args = parser.parse_args()
    if not 1 <= args.debugging_port <= 65535:
        raise SystemExit("The remote-debugging port is outside the valid range.")
    if args.subtitle_index is not None and args.subtitle_index < 0:
        raise SystemExit("The subtitle stream index must be nonnegative.")
    if (args.expect_incompatible_profile or args.force_video_transcode) and args.subtitle_index is not None:
        raise SystemExit("Profile-override checks cannot select a subtitle.")
    if not 0 <= args.seek_seconds <= 3600:
        raise SystemExit("The seek position must be within one hour.")

    hls_retry_proxy_origin = os.environ.get("OZMA_JMP_HLS_RETRY_PROXY_ORIGIN", "").strip()
    if hls_retry_proxy_origin:
        proxy = urlsplit(hls_retry_proxy_origin)
        if (
            proxy.scheme != "http" or proxy.hostname not in {"127.0.0.1", "localhost", "::1"}
            or proxy.username is not None or proxy.password is not None
            or proxy.path not in ("", "/") or proxy.query or proxy.fragment
            or proxy.port is None
        ):
            raise SystemExit("The HLS retry proxy must be an explicit loopback HTTP origin.")
        hls_retry_proxy_origin = f"http://{proxy.hostname}:{proxy.port}"

    endpoint = f"http://127.0.0.1:{args.debugging_port}/json/list"
    playback_error: BaseException | None = None
    try:
        with urllib.request.urlopen(endpoint, timeout=3) as response:
            targets = json.load(response)
    except OSError as exc:
        raise SystemExit(f"Jellyfin Media Player CDP is unavailable: {exc}") from exc
    page = next((target for target in targets if target.get("type") == "page"), None)
    if page is None:
        raise SystemExit("No Jellyfin Media Player page is available over CDP.")

    item_id_pattern = r"(?:[0-9a-fA-F]{32}|[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12})"
    match = re.search(rf"(?:[?&])id=({item_id_pattern})(?:&|$)", page.get("url", ""))
    if match is None:
        raise SystemExit("Open an item details page before qualifying playback.")
    item_id = match.group(1)

    try:
        client = websocket.create_connection(
            page["webSocketDebuggerUrl"], suppress_origin=True, timeout=15,
        )
    except (KeyError, OSError) as exc:
        raise SystemExit(f"Could not attach to the Jellyfin Media Player page: {exc}") from exc

    message_id = 0
    network_events: list[dict] = []
    pending_responses: dict[int, dict] = {}
    extension_server: ThreadingHTTPServer | None = None
    extension_thread: threading.Thread | None = None

    def call(method: str, params: dict | None = None) -> dict:
        nonlocal message_id
        message_id += 1
        current_id = message_id
        client.send(json.dumps({"id": current_id, "method": method, "params": params or {}}))
        deadline = time.monotonic() + 20
        while time.monotonic() < deadline:
            message = pending_responses.pop(current_id, None)
            if message is None:
                message = json.loads(client.recv())
            if message.get("id") != current_id:
                response_id = message.get("id")
                if isinstance(response_id, int):
                    pending_responses[response_id] = message
                    continue
                event_method = message.get("method")
                if isinstance(event_method, str) and event_method.startswith("Network."):
                    network_events.append(message)
                continue
            if "error" in message:
                raise RuntimeError(message["error"].get("message", "CDP command failed"))
            return message.get("result", {})
        raise TimeoutError(f"Timed out waiting for CDP command {method}.")

    def evaluate(expression: str, *, await_promise: bool = False):
        result = call("Runtime.evaluate", {
            "expression": expression,
            "awaitPromise": await_promise,
            "returnByValue": True,
        })
        if result.get("exceptionDetails"):
            details = result["exceptionDetails"]
            exception = details.get("exception", {})
            message = exception.get("description") or details.get("text")
            raise RuntimeError(message or "Client playback expression failed")
        return result.get("result", {}).get("value")

    class QuietStaticHandler(SimpleHTTPRequestHandler):
        def log_message(self, _format: str, *_args: object) -> None:
            return

    def bootstrap_mpv_extension() -> tuple[ThreadingHTTPServer, threading.Thread, str]:
        extension_dir = args.mpv_extension_dir.expanduser().resolve()
        if not (extension_dir / "mpvVideoPlayer.js").is_file():
            raise RuntimeError(f"MPV extension script was not found under {extension_dir}.")

        server = ThreadingHTTPServer(
            ("127.0.0.1", 0),
            partial(QuietStaticHandler, directory=str(extension_dir)),
        )
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        extension_url = f"http://127.0.0.1:{server.server_port}/"
        preload_id: str | None = None
        try:
            call("Page.enable")
            preload_source = (
                "Object.defineProperty(window,'jmpInfo',{configurable:true,"
                "set(v){try{v.scriptPath=" + json.dumps(extension_url) + "}catch(e){};"
                "Object.defineProperty(window,'jmpInfo',"
                "{value:v,writable:true,configurable:true})}});"
            )
            result = call(
                "Page.addScriptToEvaluateOnNewDocument",
                {"source": preload_source},
            )
            preload_id = result.get("identifier")
            if not preload_id:
                raise RuntimeError("CDP did not install the MPV extension preload.")
            call("Page.reload", {"ignoreCache": True})

            deadline = time.monotonic() + 20
            while time.monotonic() < deadline:
                time.sleep(0.25)
                state = evaluate("""JSON.stringify({
                  url:location.href,
                  scriptPath:window.jmpInfo?.scriptPath || null,
                  mpvVideoPlayer:typeof window._mpvVideoPlayer,
                  playButtonReady:!!document.querySelector('.btnPlay:not(.hide)')
                })""")
                state = json.loads(state) if state else {}
                current_id = re.search(
                    rf"(?:[?&])id=({item_id_pattern})(?:&|$)",
                    state.get("url", ""),
                )
                if (
                    current_id is not None
                    and current_id.group(1).casefold() == item_id.casefold()
                    and state.get("scriptPath") == extension_url
                    and state.get("mpvVideoPlayer") == "function"
                    and state.get("playButtonReady") is True
                ):
                    break
            else:
                raise RuntimeError(
                    "JMP did not register its MPV extension after the loopback bootstrap."
                )
            call("Page.removeScriptToEvaluateOnNewDocument", {"identifier": preload_id})
            return server, thread, extension_url
        except BaseException:
            if preload_id:
                try:
                    call("Page.removeScriptToEvaluateOnNewDocument", {"identifier": preload_id})
                except Exception:
                    pass
            server.shutdown()
            server.server_close()
            thread.join(timeout=5)
            raise

    def read_state() -> dict:
        raw = evaluate("""(()=>{
          const m = window.__ozmaPlaybackManager;
          const info = m?.getPlayerInfo();
          if (!info) return JSON.stringify({player:null});
          const state = m.getPlayerState();
          const positionTicks = state.PlayState.PositionTicks;
          return JSON.stringify({
            player:info.name,
            paused:state.PlayState.IsPaused,
            positionTicks:Number.isFinite(positionTicks) ? positionTicks : null,
            itemName:state.NowPlayingItem?.Name || null,
            mediaSourcePresent:!!state.MediaSource,
            playSessionPresent:!!state.PlayState.PlaySessionId
          });
        })()""")
        return json.loads(raw) if raw else {"player": None}

    def read_playback_info_summary() -> dict:
        request_ids: dict[str, dict] = {}
        for event in network_events:
            method = event.get("method")
            params = event.get("params", {})
            request_id = params.get("requestId")
            if not request_id:
                continue
            if method == "Network.requestWillBeSent":
                request = params.get("request", {})
                parsed = urlsplit(request.get("url", ""))
                if parsed.path.rstrip("/").endswith(f"/Items/{item_id}/PlaybackInfo"):
                    observation = request_ids.setdefault(request_id, {})
                    observation["method"] = request.get("method")
                    start_ticks = parse_qs(parsed.query).get("StartTimeTicks", [None])[0]
                    if start_ticks is None and request.get("postData"):
                        try:
                            start_ticks = json.loads(request["postData"]).get("StartTimeTicks")
                        except (TypeError, ValueError):
                            start_ticks = None
                    if start_ticks is not None:
                        try:
                            observation["startTimeTicks"] = int(start_ticks)
                        except (TypeError, ValueError):
                            pass
            elif method == "Network.responseReceived" and request_id in request_ids:
                response = params.get("response", {})
                request_ids[request_id]["status"] = response.get("status")
            elif method == "Network.loadingFinished" and request_id in request_ids:
                request_ids[request_id]["finished"] = True

        if not request_ids:
            return {"requestObserved": False}

        latest_id = next(reversed(request_ids))
        report = {"requestObserved": True, **request_ids[latest_id]}
        try:
            body_result = call("Network.getResponseBody", {"requestId": latest_id})
            body_text = body_result.get("body", "")
            if body_result.get("base64Encoded"):
                import base64

                body_text = base64.b64decode(body_text).decode("utf-8", errors="replace")
            payload = json.loads(body_text)
        except (RuntimeError, ValueError, KeyError, TypeError):
            report["bodyParsed"] = False
            return report

        media_sources = payload.get("MediaSources", [])
        safe_sources = []
        for source in media_sources if isinstance(media_sources, list) else []:
            streams = source.get("MediaStreams", [])
            transcoding_url = source.get("TranscodingUrl")
            transcoding_query = (
                parse_qs(urlsplit(transcoding_url).query)
                if isinstance(transcoding_url, str) else {}
            )
            safe_sources.append({
                "container": source.get("Container"),
                "supportsDirectPlay": source.get("SupportsDirectPlay"),
                "supportsDirectStream": source.get("SupportsDirectStream"),
                "supportsTranscoding": source.get("SupportsTranscoding"),
                "transcoding": {
                    "urlPresent": bool(transcoding_url),
                    "container": source.get("TranscodingContainer"),
                    "protocol": source.get("TranscodingSubProtocol")
                    or source.get("TranscodingProtocol"),
                    "videoCodec": (transcoding_query.get("VideoCodec") or [None])[0],
                    "audioCodec": (transcoding_query.get("AudioCodec") or [None])[0],
                },
                "transcodingInfo": ({
                    key: source["TranscodingInfo"].get(key)
                    for key in (
                        "Container", "VideoCodec", "AudioCodec", "IsVideoDirect",
                        "IsAudioDirect", "Protocol", "Bitrate",
                    )
                    if key in source["TranscodingInfo"]
                } if isinstance(source.get("TranscodingInfo"), dict) else None),
                "videoCodecs": sorted({
                    str(stream.get("Codec")) for stream in streams
                    if stream.get("Type") == "Video" and stream.get("Codec")
                }),
                "audioCodecs": sorted({
                    str(stream.get("Codec")) for stream in streams
                    if stream.get("Type") == "Audio" and stream.get("Codec")
                }),
            })
        report.update({
            "bodyParsed": True,
            "mediaSourceCount": len(media_sources) if isinstance(media_sources, list) else None,
            "mediaSources": safe_sources,
            "errorCode": payload.get("ErrorCode"),
        })
        return report

    try:
        if args.bootstrap_mpv_extension:
            extension_server, extension_thread, extension_url = bootstrap_mpv_extension()
            print(f"MPV extension bootstrap: {extension_url}")
        call("Network.enable")
        bootstrap = evaluate("""(async()=>{
          const entry = performance.getEntriesByType('resource').find(x =>
            /main\\.jellyfin\\.bundle\\.js/.test(x.name));
          if (!entry) throw new Error('Jellyfin Web main bundle was not loaded');
          const source = await (await fetch(entry.name)).text();
          const marker = source.indexOf('i.getPlayerInfo=function');
          if (marker < 0) throw new Error('Could not identify Jellyfin Web playback manager');
          const modules = [...source.slice(0, marker).matchAll(/[,{}](\\d+):function\\(e,t,n\\)/g)];
          if (!modules.length) throw new Error('Could not identify the playback manager module');
          const moduleId = Number(modules[modules.length - 1][1]);
          window.webpackChunk.push([[Date.now()], {}, function(require) {
            window.__ozmaWebpackRequire = require;
          }]);
          const manager = window.__ozmaWebpackRequire(moduleId).f;
          if (typeof manager?.getPlayerInfo !== 'function') {
            throw new Error('The loaded module does not expose the playback manager');
          }
          window.__ozmaPlaybackManager = manager;
          return JSON.stringify({
            moduleId,
            client:window.ApiClient?.appName?.() || 'unknown',
            clientVersion:window.ApiClient?.appVersion?.() || 'unknown'
          });
        })()""", await_promise=True)
        client_info = json.loads(bootstrap)
        client_info["client"] = unquote(client_info["client"])

        if args.expect_incompatible_profile:
            evaluate("""(()=>{
              const host = window.NativeShell?.AppHost;
              if (typeof host?.getDeviceProfile !== 'function') {
                throw new Error('Jellyfin Media Player device profile is unavailable');
              }
              window.__ozmaOriginalGetDeviceProfile = host.getDeviceProfile;
              const getProfile = host.getDeviceProfile.bind(host);
              host.getDeviceProfile = async (...args) => {
                const profile = await getProfile(...args);
                return {...profile, DirectPlayProfiles:[{
                  Type:'Video', Container:'ozma-unsupported-container'
                }]};
              };
              return true;
            })()""")
        elif args.force_video_transcode:
            evaluate("""(()=>{
              const host = window.NativeShell?.AppHost;
              if (typeof host?.getDeviceProfile !== 'function') {
                throw new Error('Jellyfin Media Player device profile is unavailable');
              }
              window.__ozmaOriginalGetDeviceProfile = host.getDeviceProfile;
              const getProfile = host.getDeviceProfile.bind(host);
              host.getDeviceProfile = async (...args) => {
                const profile = await getProfile(...args);
                const directPlayProfiles = profile.DirectPlayProfiles || [];
                const removed = directPlayProfiles.filter(x => x.Type === 'Video').length;
                if (!removed) throw new Error('Device profile has no video direct-play entries to suppress');
                window.__ozmaSuppressedVideoDirectPlayCount = removed;
                return {...profile, DirectPlayProfiles:directPlayProfiles.filter(x => x.Type !== 'Video')};
              };
              return true;
            })()""")

        evaluate("""(()=>{
          const client = window.ApiClient;
          if (typeof client?.getPlaybackInfo !== 'function') {
            throw new Error('Jellyfin Web PlaybackInfo method is unavailable');
          }
          if (window.__ozmaOriginalPlaybackInfo) {
            throw new Error('PlaybackInfo diagnostic hook is already installed');
          }
          window.__ozmaOriginalPlaybackInfo = client.getPlaybackInfo;
          client.getPlaybackInfo = async function(...args) {
            try {
              const info = await window.__ozmaOriginalPlaybackInfo.apply(this, args);
              const sources = Array.isArray(info?.MediaSources) ? info.MediaSources : [];
              window.__ozmaPlaybackInfoObservation = JSON.stringify({
                sourceCount:sources.length,
                sources:sources.map(source => ({
                  container:source.Container,
                  supportsDirectPlay:source.SupportsDirectPlay,
                  supportsDirectStream:source.SupportsDirectStream,
                  supportsTranscoding:source.SupportsTranscoding,
                  transcoding:(()=>{
                    const value=source.TranscodingUrl;
                    const url=value?new URL(value,location.href):null;
                    return {urlPresent:!!url,
                      container:source.TranscodingContainer||null,
                      protocol:source.TranscodingSubProtocol||source.TranscodingProtocol||null,
                      videoCodec:url?.searchParams.get('VideoCodec')||null,
                      audioCodec:url?.searchParams.get('AudioCodec')||null};
                  })(),
                  videoCodecs:[...new Set((source.MediaStreams||[])
                    .filter(stream => stream.Type === 'Video').map(stream => stream.Codec))],
                  audioCodecs:[...new Set((source.MediaStreams||[])
                    .filter(stream => stream.Type === 'Audio').map(stream => stream.Codec))]
                })),
                errorCode:info?.ErrorCode || null,
                suppressedVideoDirectPlayCount:window.__ozmaSuppressedVideoDirectPlayCount || 0
              });
              return info;
            } catch (error) {
              window.__ozmaPlaybackInfoObservation = JSON.stringify({
                requestFailed:true,
                status:error?.status || null,
                errorCode:error?.ErrorCode || null,
                isResponse:error instanceof Response
              });
              throw error;
            }
          };
          return true;
        })()""")
        if hls_retry_proxy_origin:
            evaluate(
                "window.__ozmaHlsRetryProxyOrigin = "
                + json.dumps(hls_retry_proxy_origin)
            )
            evaluate("""(()=>{
              const nativePlayer = window.api?.player;
              if (!nativePlayer || typeof nativePlayer.load !== 'function') {
                throw new Error('JMP native player bridge is unavailable for HLS proxy injection');
              }
              if (window.__ozmaOriginalNativePlayerLoad) {
                throw new Error('JMP native player proxy hook is already installed');
              }
              window.__ozmaOriginalNativePlayerLoad = nativePlayer.load;
              nativePlayer.load = function(url, ...args) {
                const target = new URL(url, location.href);
                if (target.pathname.toLowerCase().includes('/videos/')) {
                  window.__ozmaHlsRetryProxyPlayerPath = target.pathname;
                }
                if (target.pathname.toLowerCase().includes('/videos/')
                    && target.pathname.toLowerCase().endsWith('.m3u8')) {
                  window.__ozmaHlsRetryProxyPlayerUrlRewritten = true;
                  return window.__ozmaOriginalNativePlayerLoad.call(
                    this,
                    window.__ozmaHlsRetryProxyOrigin + target.pathname + target.search + target.hash,
                    ...args
                  );
                }
                return window.__ozmaOriginalNativePlayerLoad.call(this, url, ...args);
              };
              return true;
            })()""")

        play_action = "replay" if args.start_from_beginning else "play"
        play_selector = (
            "document.querySelector('.btnReplay:not(.hide)') || "
            "document.querySelector('.btnPlay:not(.hide)')"
            if args.start_from_beginning
            else "document.querySelector('.btnPlay:not(.hide)')"
        )
        evaluate(f"""(()=>{{
          for (const button of [...document.querySelectorAll('button')]) {{
            if (['Got It', 'Cancel'].includes(button.textContent.trim())) button.click();
          }}
          const play = {play_selector};
          if (!play) throw new Error('Visible {play_action.title()} button is unavailable');
          play.click();
          return true;
        }})()""")

        if args.expect_incompatible_profile:
            deadline = time.monotonic() + 15
            failure_text = ""
            while time.monotonic() < deadline:
                failure_text = evaluate("document.body.innerText") or ""
                if "This client isn't compatible with the media" in failure_text:
                    break
                time.sleep(0.25)
            if "This client isn't compatible with the media" not in failure_text:
                raise RuntimeError("The client did not show its no-compatible-stream error.")
            result = evaluate("""(async()=>{
              const sessions = await window.ApiClient.getSessions();
              const itemId = new URL(location.href).hash.match(/[?&]id=([^&]+)/)?.[1];
              const activeSessions = sessions.filter(x => x.NowPlayingItem?.Id === itemId);
              const player = window.__ozmaPlaybackManager?.getPlayerInfo();
              return JSON.stringify({
                explicitErrorShown:true,
                duplicateErrorDialog:document.body.innerText.includes(
                  'There was an error processing the request'),
                player:player?.name || null,
                activeSessions:activeSessions.length
              });
            })()""", await_promise=True)
            failure_result = json.loads(result) if result else {}
            if (
                failure_result.get("explicitErrorShown") is not True
                or failure_result.get("player") is not None
                or failure_result.get("activeSessions") != 0
            ):
                raise RuntimeError(f"No-compatible-stream handling failed: {failure_result}")
            failure_result["playbackInfo"] = read_playback_info_summary()
            print(json.dumps({
                "client": client_info["client"],
                "clientVersion": client_info["clientVersion"],
                "itemName": "unsupported direct-play profile fixture",
                **failure_result,
            }, indent=2, sort_keys=True))
            return

        deadline = time.monotonic() + 20
        start = {"player": None}
        while time.monotonic() < deadline:
            time.sleep(0.25)
            start = read_state()
            if (
                start.get("player")
                and start.get("mediaSourcePresent") is True
                and start.get("playSessionPresent") is True
                and isinstance(start.get("positionTicks"), (int, float))
            ):
                break
            if evaluate(
                "document.body.innerText.includes('Unable to find a valid media source to play')"
            ):
                break
        accepted_players = {"MPV Video Player"}
        if args.allow_html_player:
            accepted_players.add("Html Video Player")
        if start.get("player") not in accepted_players:
            diagnostic = {
                "player": start.get("player"),
                "state": start,
                "playbackInfo": read_playback_info_summary(),
                "clientPlaybackInfo": evaluate(
                    "window.__ozmaPlaybackInfoObservation || null"
                ),
                "visibleNoSourceError": bool(evaluate(
                    "document.body.innerText.includes('Unable to find a valid media source to play')"
                )),
            }
            raise RuntimeError(
                "A qualified video player did not start: "
                + json.dumps(diagnostic, sort_keys=True)
            )
        if start.get("paused") is not False:
            raise RuntimeError(f"Native MPV player did not enter playback: {start}")

        advance_timeout = 30 if hls_retry_proxy_origin else 5
        advance_deadline = time.monotonic() + advance_timeout
        advancing = read_state()
        while (
            advancing.get("positionTicks", 0) <= start.get("positionTicks", 0)
            and time.monotonic() < advance_deadline
        ):
            time.sleep(0.25)
            advancing = read_state()
        if advancing.get("positionTicks", 0) <= start.get("positionTicks", 0):
            raise RuntimeError(
                f"Native player position did not advance within {advance_timeout} seconds; "
                + json.dumps({
                    "mpv_url_rewritten": evaluate(
                        "window.__ozmaHlsRetryProxyPlayerUrlRewritten === true"
                    ),
                    "mpv_url_path": evaluate(
                        "window.__ozmaHlsRetryProxyPlayerPath || null"
                    ),
                }, sort_keys=True)
            )

        report = {
            "client": client_info["client"],
            "clientVersion": client_info["clientVersion"],
            "player": start["player"],
            "itemName": advancing.get("itemName"),
            "positionAdvanced": True,
            "startFromBeginning": args.start_from_beginning,
            "playbackInfo": read_playback_info_summary(),
            "clientPlaybackInfo": evaluate(
                "window.__ozmaPlaybackInfoObservation || null"
            ),
            "hlsRetryProxyPlayerUrlRewritten": evaluate(
                "window.__ozmaHlsRetryProxyPlayerUrlRewritten === true"
            ),
            "hlsRetryProxyPlayerPath": evaluate(
                "window.__ozmaHlsRetryProxyPlayerPath || null"
            ),
        }
        if args.force_video_transcode:
            sources = report["playbackInfo"].get("mediaSources", [])
            transcode_sources = [
                source for source in sources
                if source.get("supportsTranscoding") is True
                and source.get("supportsDirectPlay") is False
                and source.get("transcoding", {}).get("urlPresent") is True
                and source.get("transcoding", {}).get("videoCodec") == "h264"
            ]
            if not transcode_sources:
                raise RuntimeError(
                    "The real client did not receive an H.264 video-transcode source: "
                    + json.dumps(report["playbackInfo"], sort_keys=True)
                )
            report["forcedVideoDirectPlayProfilesSuppressed"] = evaluate(
                "window.__ozmaSuppressedVideoDirectPlayCount || 0"
            )
            report["videoTranscodeSelected"] = True
        if start["player"] == "MPV Video Player":
            report["nativePlayer"] = start["player"]

        if args.subtitle_index is not None:
            selected = evaluate(f"""(()=>{{
              const manager = window.__ozmaPlaybackManager;
              const player = manager.getPlayers().find(x => x.name === 'MPV Video Player');
              const source = player?._currentPlayOptions?.mediaSource;
              const stream = source?.MediaStreams?.find(x =>
                x.Index === {args.subtitle_index} && x.Type === 'Subtitle');
              if (!stream) throw new Error('Requested subtitle stream is unavailable');
              if (!stream.DisplayTitle) throw new Error('Subtitle stream has no display title');
              const menuButton = document.querySelector('.btnSubtitles');
              if (!menuButton) throw new Error('Visible subtitle menu button is unavailable');
              menuButton.click();
              return JSON.stringify({{index:stream.Index,codec:stream.Codec,
                language:stream.Language,displayTitle:stream.DisplayTitle,
                isForced:stream.IsForced === true}});
            }})()""")
            subtitle = json.loads(selected)
            label = json.dumps(subtitle["displayTitle"])
            menu_ready = False
            deadline = time.monotonic() + 5
            while time.monotonic() < deadline:
                menu_ready = evaluate(
                    f"[...document.querySelectorAll('.actionSheetItemText')].some(x => "
                    f"x.textContent.trim() === {label})"
                )
                if menu_ready:
                    break
                time.sleep(0.1)
            if not menu_ready:
                raise RuntimeError(
                    f"Subtitle menu does not contain the projected track label: "
                    f"{subtitle['displayTitle']}"
                )
            evaluate(f"""(()=>{{
              const menuItemText = [...document.querySelectorAll('.actionSheetItemText')]
                .find(x => x.textContent.trim() === {label});
              const menuItem = menuItemText?.closest('button.listItem');
              if (!menuItem) throw new Error('Subtitle menu track has no selectable row');
              menuItem.click();
              return true;
            }})()""")
            time.sleep(0.5)
            selected_index = evaluate(
                "window.__ozmaPlaybackManager.getPlayerState().PlayState.SubtitleStreamIndex"
            )
            if selected_index != args.subtitle_index:
                raise RuntimeError(
                    f"Subtitle menu selected stream {selected_index}, "
                    f"expected {args.subtitle_index}"
                )
            subtitle["selectedVia"] = "visible-subtitle-menu"
            report["subtitle"] = subtitle
            time.sleep(0.5)

        seek_ticks = round(args.seek_seconds * 10_000_000)
        evaluate(f"window.__ozmaPlaybackManager.seek({seek_ticks})")
        time.sleep(0.75)
        after_seek = read_state()
        seek_position = after_seek.get("positionTicks", 0) / 10_000_000
        if abs(seek_position - args.seek_seconds) > 2.0:
            raise RuntimeError(f"Seek did not reach its target: {after_seek}")
        report["seekSeconds"] = round(seek_position, 2)

        player_name = json.dumps(start["player"])
        evaluate("window.__ozmaPlaybackManager.getPlayers().find(x => "
                 f"x.name === {player_name}).pause()")
        time.sleep(0.75)
        paused_first = read_state()
        time.sleep(1.0)
        paused_second = read_state()
        if paused_first.get("paused") is not True or paused_second.get("paused") is not True:
            raise RuntimeError("Native player did not remain paused.")
        paused_delta = abs(
            paused_second.get("positionTicks", 0) - paused_first.get("positionTicks", 0)
        )
        if paused_delta > 1_000_000:
            raise RuntimeError("Native player position advanced while paused.")
        report["pausedAtSeconds"] = round(paused_second.get("positionTicks", 0) / 10_000_000, 2)

        evaluate("window.__ozmaPlaybackManager.getPlayers().find(x => "
                 f"x.name === {player_name}).unpause()")
        time.sleep(1.0)
        resumed = read_state()
        if resumed.get("paused") is not False or resumed.get("positionTicks", 0) <= paused_second.get("positionTicks", 0):
            raise RuntimeError("Native player did not resume advancing.")
        report["resumedAtSeconds"] = round(resumed.get("positionTicks", 0) / 10_000_000, 2)

        print(json.dumps(report, indent=2, sort_keys=True))
    except BaseException as exc:
        playback_error = exc
        raise
    finally:
        try:
            try:
                evaluate("""(()=>{
                  const host = window.NativeShell?.AppHost;
                  if (window.ApiClient && window.__ozmaOriginalPlaybackInfo) {
                    window.ApiClient.getPlaybackInfo = window.__ozmaOriginalPlaybackInfo;
                    delete window.__ozmaOriginalPlaybackInfo;
                    delete window.__ozmaPlaybackInfoObservation;
                  }
                  delete window.__ozmaHlsRetryProxyOrigin;
                  if (window.api?.player && window.__ozmaOriginalNativePlayerLoad) {
                    window.api.player.load = window.__ozmaOriginalNativePlayerLoad;
                  }
                  delete window.__ozmaOriginalNativePlayerLoad;
                  delete window.__ozmaHlsRetryProxyPlayerUrlRewritten;
                  delete window.__ozmaHlsRetryProxyPlayerPath;
                  if (host && window.__ozmaOriginalGetDeviceProfile) {
                    host.getDeviceProfile = window.__ozmaOriginalGetDeviceProfile;
                    delete window.__ozmaOriginalGetDeviceProfile;
                  }
                  return true;
                })()""")
                evaluate("window.__ozmaPlaybackManager?.stop()", await_promise=True)
                cleanup = evaluate(f"""(async()=>{{
                  const manager = window.__ozmaPlaybackManager;
                  const itemId = {json.dumps(item_id)};
                  const deadline = Date.now() + 15000;
                  let activeForItem = [];
                  let player = manager?.getPlayerInfo();
                  do {{
                    const sessions = await window.ApiClient.getSessions();
                    activeForItem = sessions.filter(x => x.NowPlayingItem?.Id === itemId);
                    player = manager?.getPlayerInfo();
                    if (activeForItem.length === 0 || Date.now() >= deadline) break;
                    await new Promise(resolve => setTimeout(resolve, 300));
                  }} while (Date.now() < deadline);
                  if (player?.isLocalPlayer && activeForItem.length === 0) {{
                    manager.setActivePlayer('localplayer');
                    player = manager.getPlayerInfo();
                  }}
                  return JSON.stringify({{
                    player:player?.name || null,
                    activeSessions:activeForItem.length,
                    waitedForSessionClose:true
                  }});
                }})()""", await_promise=True)
                cleanup_result = json.loads(cleanup) if cleanup else {}
                if cleanup_result.get("player") is not None or cleanup_result.get("activeSessions") != 0:
                    raise RuntimeError(f"Playback cleanup failed: {cleanup_result}")
                print("Cleanup:", json.dumps(cleanup_result, sort_keys=True))
                if args.expect_incompatible_profile:
                    call("Page.reload", {"ignoreCache": True})
                    time.sleep(2)
            except Exception as cleanup_error:
                if playback_error is None:
                    raise
                print(
                    f"Cleanup verification also failed after playback error: {cleanup_error}",
                    file=sys.stderr,
                )
        finally:
            client.close()
            if extension_server is not None:
                extension_server.shutdown()
                extension_server.server_close()
            if extension_thread is not None:
                extension_thread.join(timeout=5)


if __name__ == "__main__":
    main()
