"""Line-oriented driver for the Rust paired offline admission integration test."""

import json
import os
from pathlib import Path
import re
import sys

from fastapi import FastAPI
from fastapi.testclient import TestClient

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "controller"))
from federation_pair import build_router  # noqa: E402


def main(pair_file, handoff_file, resume=None, sid=None, revision=None):
    os.environ["OZMA_FEDERATION_PAIR_FILE"] = pair_file
    os.environ["OZMA_FEDERATION_HANDOFF_FILE"] = handoff_file
    app = FastAPI()
    app.include_router(build_router(
        lambda request: None,
        origin_allowed=lambda origin: re.fullmatch(r"http://127\.0\.0\.1:[0-9]{1,5}", origin),
    ))
    base = "/api/v1/federation/pair"
    with TestClient(app) as client:
        def step(state, action=None):
            response = (client.post(f"{base}/{action}", json=body) if action else client.get(base))
            if response.status_code != 200 or response.json().get("state") != state:
                raise RuntimeError
            return response.json()

        if resume is None:
            body = {"revision": step("offered")["revision"]}
            sid = step("pending", "request")["session_id"]
            print(json.dumps({"session_id": sid}), flush=True)
            if input() != "approved":
                raise RuntimeError
            os.execv(sys.executable, [sys.executable, __file__, pair_file, handoff_file,
                                      "approved", sid, body["revision"]])
        body = {"revision": revision}
        recovered = step(resume)
        if recovered["session_id"] != sid or recovered["revision"] != revision:
            raise RuntimeError
        if resume == "approved":
            step("active", "start")
            print("started", flush=True)
            if input() != "stop":
                raise RuntimeError
            os.execv(sys.executable, [sys.executable, __file__, pair_file, handoff_file,
                                      "active", sid, revision])
        if resume != "active":
            raise RuntimeError
        step("ended", "stop")
        print("stopped", flush=True)


if __name__ == "__main__":
    try:
        main(*sys.argv[1:])
    except Exception:
        sys.exit("Pair controller integration failed")
