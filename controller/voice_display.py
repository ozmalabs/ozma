"""Run a private Xvfb display with an mpv receiver for Ozma voice playback."""

from __future__ import annotations

import argparse
import asyncio
import fcntl
import json
import os
from pathlib import Path
import secrets
import signal


class DisplayError(RuntimeError):
    """The virtual display did not start or confirm playback."""


class PlaybackRejected(DisplayError):
    """The receiver explicitly rejected the load before starting it."""


class PlaybackUnknown(DisplayError):
    """A dispatched load could not be reconciled; do not replace it blindly."""


class DisplayOccupied(DisplayError):
    """The requested transition would replace active playback."""


async def play(
    socket: Path, url: str, authorization: str = "", *, live: bool = False, replace: bool = True,
) -> None:
    """Load a movie, then wait for decoded video and advancing playback."""
    try:
        with socket.with_name("play.lock").open("a") as lock:
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                raise DisplayError("The virtual display is already starting a movie.") from None
            await _load_and_confirm(socket, url, authorization, live=live, replace=replace)
    except OSError:
        raise DisplayError("The virtual display is unavailable.") from None


async def _load_and_confirm(socket: Path, url: str, authorization: str, *, live: bool, replace: bool) -> None:
    dispatched = False
    try:
        async with asyncio.timeout(30):
            reader, writer = await asyncio.open_unix_connection(socket)
            try:
                request_id = 0
                file_loaded = False

                async def command(*args):
                    nonlocal request_id, file_loaded
                    request_id += 1
                    writer.write(json.dumps({"command": args, "request_id": request_id}).encode() + b"\n")
                    await writer.drain()
                    while line := await reader.readline():
                        response = json.loads(line)
                        if response.get("event") == "file-loaded":
                            file_loaded = True
                        if response.get("request_id") == request_id:
                            return response
                    raise DisplayError("The virtual display stopped responding.")

                if not replace:
                    idle = await command("get_property", "idle-active")
                    if idle.get("error") != "success" or idle.get("data") is not True:
                        raise DisplayOccupied("The virtual display is already in use. The movie is ready when you are.")
                headers = [f"Authorization: {authorization}"] if authorization else []
                header = await command("set_property", "http-header-fields", headers)
                if header.get("error") != "success":
                    raise DisplayError("The virtual display could not configure playback.")
                dispatched = True
                loaded = await command("loadfile", url, "replace")
                if loaded.get("error") != "success":
                    raise PlaybackRejected("The virtual display did not accept the stream.")
                last_position = None
                while True:
                    current = (await command("get_property", "path")).get("data")
                    video = (await command("get_property", "video-out-params")).get("data")
                    position = (await command("get_property", "time-pos")).get("data")
                    advancing = (
                        isinstance(position, (int, float)) and last_position is not None and position > last_position
                    )
                    if file_loaded and current == url and video and advancing:
                        return
                    last_position = position if isinstance(position, (int, float)) else None
                    await asyncio.sleep(0.25)
            finally:
                writer.close()
    except (PlaybackRejected, DisplayOccupied):
        raise
    except (DisplayError, OSError, TimeoutError, ValueError):
        if dispatched:
            raise PlaybackUnknown("Playback may have started, but I couldn't verify it on the virtual display.") from None
        raise DisplayError("I couldn't confirm that playback started on the virtual display.") from None


async def serve(directory: Path, size: str) -> None:
    directory = directory.resolve()
    directory.mkdir(mode=0o700)
    auth = directory / "Xauthority"
    socket = directory / "mpv.sock"
    display_info = directory / "display"
    # FamilyWild lets Xvfb allocate a free display number via -displayfd.
    cookie = secrets.token_hex(16)
    auth.touch(mode=0o600)
    xauth = await asyncio.create_subprocess_exec(
        "xauth", "-f", str(auth), "nmerge", "-", stdin=asyncio.subprocess.PIPE
    )
    await xauth.communicate(f"ffff 0000 0000 0012 4d49542d4d414749432d434f4f4b49452d31 0010 {cookie}\n".encode())
    if xauth.returncode:
        raise DisplayError("Could not create virtual display authorization.")

    xvfb = await asyncio.create_subprocess_exec(
        "Xvfb", "-displayfd", "1", "-screen", "0", f"{size}x24", "-nolisten", "tcp",
        "-auth", str(auth), stdout=asyncio.subprocess.PIPE,
    )
    player = None
    waiters = []
    try:
        async with asyncio.timeout(10):
            assert xvfb.stdout is not None
            display_number = (await xvfb.stdout.readline()).decode().strip()
            if not display_number.isdecimal():
                raise DisplayError("Xvfb did not allocate a display.")
            display = f":{display_number}"
            env = {**os.environ, "DISPLAY": display, "XAUTHORITY": str(auth)}
            player = await asyncio.create_subprocess_exec(
                "mpv", "--no-config", "--idle=yes", "--force-window=yes", "--fullscreen",
                "--vo=x11", "--no-audio", "--really-quiet", f"--input-ipc-server={socket}", env=env,
            )
            while not socket.is_socket():
                if player.returncode is not None:
                    raise DisplayError("mpv exited before the virtual display was ready.")
                await asyncio.sleep(0.05)
        display_info.write_text(display + "\n")
        print(f"Virtual display {display}; playback socket {socket}", flush=True)
        waiters = [asyncio.create_task(process.wait()) for process in (xvfb, player)]
        await asyncio.wait(waiters, return_when=asyncio.FIRST_COMPLETED)
        raise DisplayError("The virtual display exited.")
    finally:
        for process in (player, xvfb):
            if process is not None and process.returncode is None:
                process.terminate()
                try:
                    await asyncio.wait_for(process.wait(), 3)
                except TimeoutError:
                    process.kill()
                    await process.wait()
        for waiter in waiters:
            waiter.cancel()
        for path in (socket, display_info, auth, directory / "play.lock"):
            path.unlink(missing_ok=True)
        directory.rmdir()


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--directory", type=Path, required=True, help="New private runtime directory")
    parser.add_argument("--size", choices=("1280x720", "1920x1080"), default="1280x720")
    args = parser.parse_args()
    async def run() -> None:
        task = asyncio.current_task()
        assert task is not None
        asyncio.get_running_loop().add_signal_handler(signal.SIGTERM, task.cancel)
        await serve(args.directory, args.size)

    try:
        asyncio.run(run())
    except (KeyboardInterrupt, asyncio.CancelledError):
        pass
    except (DisplayError, OSError, TimeoutError) as exc:
        parser.exit(1, f"{exc}\n")


if __name__ == "__main__":
    main()
