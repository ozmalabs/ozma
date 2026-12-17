# SPDX-License-Identifier: AGPL-3.0-only
"""ASGI app for the --core-auth edge tests: reports what reached it."""
from fastapi import FastAPI, Request, WebSocket
from ozma_capability.asgi import capability_context

app = FastAPI()


def seen(request):
    ctx = capability_context(request)
    return {
        'path': request.url.path,
        'query': request.url.query,
        'authorization': request.headers.getlist('authorization'),
        'cookie': request.headers.get('cookie'),
        'carriers': [n for n in request.headers.keys() if n.startswith('x-ozma-legacy-')],
        'jwt_key_file': __import__('os').environ.get('OZMA_JWT_KEY_FILE'),
        'users_file': __import__('os').environ.get('OZMA_CORE_USERS_FILE'),
        'mesh_registry': __import__('os').environ.get('OZMA_CORE_MESH_REGISTRY'),
        'key_data_dir': __import__('os').environ.get('OZMA_CORE_KEY_DATA_DIR'),
        'principal': ctx.principal,
        'scopes': list(ctx.scopes),
    }


@app.get('/health')
async def health(request: Request):
    return seen(request)


@app.api_route('/echo', methods=['GET', 'POST'])
async def echo(request: Request):
    return seen(request)


@app.api_route('/api/v1/turn/credentials', methods=['GET', 'POST'])
async def turn(request: Request):
    return seen(request)


_enrollments = 0

@app.post('/api/v1/mesh/ca/enroll')
async def enroll(request: Request):
    global _enrollments
    observation = seen(request)
    if observation['authorization'] != ['Bearer one-time-enroll']:
        from fastapi.responses import JSONResponse
        return JSONResponse({'detail': 'Invalid enrollment credential'}, status_code=401)
    _enrollments += 1
    observation['enrollments'] = _enrollments
    return observation



@app.get('/api/v1/pairing')
async def pairing(request: Request):
    return seen(request)


@app.websocket('/api/v1/events')
async def events(ws: WebSocket):
    ctx = capability_context(ws)
    await ws.accept()
    await ws.send_json({'query': ws.url.query, 'principal': dict(ctx.principal) if ctx.principal else None, 'scopes': list(ctx.scopes)})
    await ws.close()
