import pytest

from controller import voice_catalog
from controller.intent_fulfillment import Status


@pytest.mark.asyncio
async def test_catalogue_selection_preserves_named_source_and_stops_on_unknown(monkeypatch):
    calls = []

    async def call(catalog, operation, payload):
        calls.append((catalog.provider, operation))
        if operation == "search":
            assert payload["destination"] == "desk"
            return {"offers": [{"subject": "tmdb:1", "title": "Movie", "destination": "desk",
                                "reference": "opaque", "entitlement": "included"}]}
        if catalog.provider == "one":
            raise TimeoutError
        return {"status": "playing", "subject": "tmdb:1", "destination": "desk"}

    monkeypatch.setattr(voice_catalog, "_call", call)
    catalogs = [voice_catalog.Catalog(provider=provider, endpoint="https://catalog.example", destinations=["desk"])
                for provider in ("one", "two")]
    assert (await voice_catalog.play_catalog_movie("Movie", catalogs, source=None, destination="desk")).status == Status.UNKNOWN
    assert calls == [("one", "search"), ("two", "search"), ("one", "play")]
    calls.clear()
    assert (await voice_catalog.play_catalog_movie("Movie", catalogs, source="two", destination="desk")).status == Status.FULFILLED
    assert calls == [("two", "search"), ("two", "play")]


@pytest.mark.asyncio
async def test_catalogue_launch_receipt_does_not_claim_playback(monkeypatch):
    calls = []

    async def call(catalog, operation, payload):
        calls.append((operation, payload))
        if operation == "search":
            return {"offers": [{
                "subject": "tmdb:45745", "title": "Sintel", "destination": "desk",
                "reference": "opaque", "entitlement": "included",
            }]}
        return {"status": "launched", "subject": "tmdb:45745", "destination": "desk"}

    monkeypatch.setattr(voice_catalog, "_call", call)
    catalog = voice_catalog.Catalog(
        provider="streaming", endpoint="https://catalog.example", destinations=["desk"],
    )
    result = await voice_catalog.play_catalog_movie(
        "Sintel", [catalog], source=None, destination="desk",
    )
    assert result.status == Status.LAUNCHED
    assert "playback has not been verified" in result.message
    assert [operation for operation, _payload in calls] == ["search", "play"]


@pytest.mark.asyncio
async def test_mismatched_launch_receipt_remains_unknown(monkeypatch):
    async def call(_catalog, operation, _payload):
        if operation == "search":
            return {"offers": [{
                "subject": "tmdb:45745", "title": "Sintel", "destination": "desk",
                "reference": "opaque", "entitlement": "included",
            }]}
        return {"status": "launched", "subject": "tmdb:other", "destination": "desk"}

    monkeypatch.setattr(voice_catalog, "_call", call)
    catalog = voice_catalog.Catalog(
        provider="streaming", endpoint="https://catalog.example", destinations=["desk"],
    )
    result = await voice_catalog.play_catalog_movie(
        "Sintel", [catalog], source=None, destination="desk",
    )
    assert result.status == Status.UNKNOWN
    assert "hasn't verified playback" in result.message


@pytest.mark.asyncio
@pytest.mark.parametrize('utterance', ['movie night', 'play Movie on the desk', 'play Movie from One on the desk'])
async def test_movie_phrases_use_same_planner_and_destination(monkeypatch, utterance):
    from controller import voice_terminal
    calls = []

    async def hear(*args, **kwargs):
        return utterance

    async def call(catalog, operation, data):
        calls.append((catalog.provider, operation))
        assert data['destination'] == 'desk'
        if operation == 'search':
            offer = dict(subject='edition:1', title='Movie', destination='desk', reference='one', entitlement='included')
            return {'offers': [offer, dict(offer, subject='edition:2', entitlement='rental')]}
        return {'status': 'playing', 'subject': 'edition:1', 'destination': 'desk'}

    monkeypatch.setattr(voice_terminal, 'transcribe', hear)
    monkeypatch.setattr(voice_catalog, '_call', call)
    config = voice_terminal.VoiceConfig(
        nemo_origin='http://localhost', catalogs=[dict(provider=p, endpoint='https://example.org', destinations=['desk'])
                                                for p in ('Two', 'One')],
        intents={'film': dict(phrases=['movie night'], intent=dict(scope='home', subject='Movie', outcome='play-movie',
                                                                  evidence='advancing-video', destination='desk'))},
        planners=[dict(scope='home', id='by-provider', outcomes=['play-movie'],
                       operation=dict(contract='ozma.planner-local', revision='1', name='provider-order'))],
    )
    assert await voice_terminal.run_turn(config, b'', '', None) == 'Playing Movie from One.'
    assert calls == ([] if 'from One' in utterance else [('Two', 'search')]) + [('One', 'search'), ('One', 'play')]


@pytest.mark.asyncio
async def test_ambiguous_included_editions_never_dispatch(monkeypatch):
    async def search(catalog, operation, data):
        assert operation == 'search'
        offer = dict(title='Movie', destination='desk', reference='item', entitlement='included')
        return {'offers': [dict(offer, subject=s) for s in ('one', 'another')]}

    monkeypatch.setattr(voice_catalog, '_call', search)
    catalog = voice_catalog.Catalog(provider='one', endpoint='https://example.org', destinations=['desk'])
    assert (await voice_catalog.play_catalog_movie('Movie', [catalog], source=None, destination='desk')).status == Status.REJECTED
