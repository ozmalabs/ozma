import asyncio
from pathlib import Path
from types import SimpleNamespace

from controller import voice_sequences as seq


def test_nested_continuity(tmp_path, monkeypatch):
    config = SimpleNamespace(
        jellyfin=SimpleNamespace(origin="http://localhost", user_id="viewer"),
        sequences=seq.SequenceConfig(
            state_path=tmp_path / "cursor",
            playlists={"Animal Shows": ["series:Zoo", "series:Vet"]},
        ),
    )

    class Adapter:
        current = None

        async def find(self, title, kind):
            return {"Name": title.title(), "Id": title}

        async def episodes(self, series):
            return [
                {
                    "Name": f"Pilot {n}",
                    "Id": series["Id"] + str(n),
                    "UserData": {"Played": False},
                }
                for n in (1, 2)
            ]

        def path(self, item):
            return item["Id"]

        async def command(self, *args):
            if args == ("get_property", "path"):
                return self.current
            if args == ("get_property", "time-pos"):
                return 8

        async def start(self, path):
            self.current = path

    adapter = Adapter()
    monkeypatch.setattr(seq, "SequenceAdapter", lambda *_: adapter)

    def say(text):
        return asyncio.run(seq.handle_sequence(text, config, "token"))

    for _ in range(2):
        assert "Zoo: Pilot 1" in say("What is the next show in Animal Shows?")
    assert "2 of 2" in say("How many episodes do I have to go on Zoo?")
    assert "latest unwatched" in say("Is there a new Zoo out yet?")
    assert not list(tmp_path.iterdir())
    assert "Zoo: Pilot 1" in say("Play Animal Shows")
    assert "38 seconds" in say("skip forward 30 seconds")
    assert "0 seconds" in say("restart this")
    assert "Vet: Pilot 1" in say("skip this episode")
    assert "Zoo: Pilot 2" in say("next episode")
    assert asyncio.run(seq.checkpoint_sequence(config, adapter.current, 72))
    adapter.current = None
    assert "72 seconds" in say("resume")
    assert "Saved" in say("Create a playlist called Friday with Serenity then Serenity")
    assert "Serenity" in say("Play Friday")
    assert "Serenity" in say("next film")
    assert "No more eligible" in say("next film")
    assert "A New Hope" in say("Play Star Wars in Machete Order")
    assert "Empire" in say("next film")
    owner = seq.playback_owner.set('fixture-owner')
    try:
        assert 'Zoo' in say('Play Animal Shows')
    finally:
        seq.playback_owner.reset(owner)
    assert 'ozma_owner=fixture-owner' in adapter.current
    assert seq.active_intent(config)['occurrence'] == 'fixture-owner'
    assert seq.record_handoff(config, 'fixture-owner', fixture='game', trigger='observed')
    assert 'Vet' in say('next episode')
    assert 'ozma_owner=fixture-owner' in adapter.current
    assert seq.active_intent(config)['fixture'] == 'game'
    config.jellyfin.display_socket = Path('/another-receiver')
    assert seq.active_intent(config) is None
    assert not seq.record_handoff(config, 'fixture-owner', fixture='other')


def test_live_read_only_entry(tmp_path):
    """Exercise the actual MediaRouter HTTP client with a local provider fixture."""
    from http.server import BaseHTTPRequestHandler, HTTPServer
    import json
    from threading import Thread

    class Library(BaseHTTPRequestHandler):
        def do_GET(self):
            assert self.headers["Authorization"] == (
                'MediaBrowser Client="Ozma", Device="Ozma Controller", '
                'DeviceId="ozma-controller", Version="1.0.0", Token="fixture"'
            )
            rows = (
                [{"Name": "Zoo", "Id": "a" * 32, "Type": "Series"}]
                if self.path.startswith("/Items?")
                else [
                    {
                        "Name": "Pilot",
                        "Id": "b" * 32,
                        "IndexNumber": 1,
                        "ParentIndexNumber": 1,
                        "UserData": {"Played": False},
                    }
                ]
            )
            self.send_response(200)
            self.end_headers()
            self.wfile.write(json.dumps({"Items": rows}).encode())

    with HTTPServer(("127.0.0.1", 0), Library) as server:
        thread = Thread(target=server.serve_forever)
        thread.start()
        try:
            config = SimpleNamespace(
                jellyfin=SimpleNamespace(
                    origin=f"http://127.0.0.1:{server.server_port}",
                    user_id="fixture",
                    display_socket=Path("/unused"),
                ),
                sequences=seq.SequenceConfig(
                    state_path=tmp_path / "state",
                    playlists={"Animal Shows": ["series:Zoo"]},
                ),
            )
            assert (
                asyncio.run(
                    seq.handle_sequence(
                        "What is next in Animal Shows?", config, "fixture"
                    )
                )
                == "Next in animal shows: Zoo: Pilot."
            )
            assert not list(tmp_path.iterdir())
        finally:
            server.shutdown()
            thread.join()
