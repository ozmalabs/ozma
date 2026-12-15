# SPDX-License-Identifier: AGPL-3.0-only
"""ASGI app for the ozma-controller edge tests (served with --legacy-asgi-app)."""
import asyncio

from fastapi import FastAPI, Request, WebSocket
from fastapi.responses import JSONResponse, PlainTextResponse, Response, StreamingResponse

app = FastAPI()
started = {'lifespan': False}


@app.on_event('startup')
async def _startup():
    started['lifespan'] = True


def describe(request):
    return {
        'path': request.url.path,
        'raw_path': request.scope.get('raw_path', b'').decode('latin-1'),
        'query': request.url.query,
        'client': list(request.client) if request.client else None,
        'server': list(request.scope['server']) if request.scope.get('server') else None,
        'authorization': request.headers.getlist('authorization'),
        'cookie': request.headers.get('cookie'),
        'carriers': [n for n in request.headers.keys() if n.startswith('x-ozma-legacy-')],
        'lifespan': started['lifespan'],
    }


@app.get('/echo')
async def echo(request: Request):
    response = JSONResponse(describe(request))
    response.set_cookie('session', 'abc')
    return response


@app.get('/')
async def root(request: Request):
    return describe(request)


@app.get('/ui/')
async def ui(request: Request):
    return describe(request)


@app.get('/items/{item}')
async def item(item: str, request: Request):
    return {'item': item, **describe(request)}


@app.post('/echo')
async def echo_post(request: Request):
    body = await request.body()
    return Response(content=body, media_type='application/octet-stream', status_code=201)


@app.get('/big')
async def big():
    return PlainTextResponse('z' * 100_000)


@app.get('/stream')
async def stream():
    async def gen():
        for i in range(3):
            yield f'data: {i}\n\n'.encode()
            await asyncio.sleep(0.5)
    return StreamingResponse(gen(), media_type='text/event-stream')


@app.websocket('/ws/{name}')
async def ws(websocket: WebSocket, name: str):
    if websocket.query_params.get('deny'):
        await websocket.close(code=4001)
        return
    await websocket.accept(subprotocol='echo.v1' if 'echo.v1' in websocket.scope['subprotocols'] else None)
    client = websocket.client
    await websocket.send_json({'name': name, 'path': websocket.url.path,
                               'client': list(client) if client else None,
                               'cookie': websocket.headers.get('cookie')})
    while True:
        message = await websocket.receive_text()
        if message == 'bye':
            await websocket.close(code=1000)
            return
        await websocket.send_text('echo:' + message)


@app.post('/crash')
async def crash():
    import os
    asyncio.get_running_loop().call_later(0.05, os._exit, 3)
    return {'crashing': True}
