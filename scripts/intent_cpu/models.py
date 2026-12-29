"""CPU-only inference adapters. No graph access or device actions."""

import json
import os
import resource
import sys
import time
from pathlib import Path

from weights import CACHE, PACKS

LABELS = {
    "observe": "watch screen with audio without controlling",
    "preview": "quick preview thumbnail",
    "control": "keyboard or mouse control only",
    "desktop": "interactive remote desktop with screen and input",
    "none": "no matching request or unsupported operation",
}


def question(device):
    return f"Which operation is requested for {device} specifically? Respect negation. Choose none if unclear."


def encoder(name, root):
    import numpy as np
    import onnxruntime as ort
    from tokenizers import Tokenizer

    tok = Tokenizer.from_file(str(next(root.rglob("tokenizer.json"))))
    opt = ort.SessionOptions()
    opt.intra_op_num_threads = 4
    session = ort.InferenceSession(
        str(next(root.rglob("*.onnx"))), opt, providers=["CPUExecutionProvider"]
    )

    def predict(text, device):
        feed = {}
        if name == "kai":
            ids = tok.encode(f"Context:\n{text}").ids
            ids += tok.encode(
                f"\n\nTask type: choice\nQuestion:\n{question(device)}\nOptions:"
            ).ids
            positions = []
            for key, desc in LABELS.items():
                data = json.dumps(
                    {"description": desc, "key": key}, separators=(",", ":")
                )
                ids += tok.encode(f"\n<option>\n{data}\n</option>").ids
                positions.append(len(ids) - 1)
            ids += tok.encode(
                "\n\nSelect the single option best supported by the context and instructions.\nDecision:"
            ).ids
            feed.update(
                answer_pos=np.array([len(ids) - 1]), option_pos=np.array([positions])
            )
        else:
            prefix = "".join("<<LABEL>>" + label for label in LABELS.values())
            ids = tok.encode(prefix + "<<SEP>>" + question(device) + "\n" + text).ids
        feed.update(
            input_ids=np.array([ids]),
            attention_mask=np.ones((1, len(ids)), dtype=np.int64),
        )
        scores = session.run(None, feed)[0][0]
        assert len(scores) == len(LABELS) and np.isfinite(scores).all()
        return list(LABELS)[scores.argmax()], scores.tolist()

    return predict


def gliner(root):
    from gliner2 import AutoExtractor

    model = AutoExtractor.from_pretrained(str(root), map_location="cpu")

    def predict(text, device):
        key = "operation for " + device
        schema = (
            model.create_schema()
            .entities(["computer name"])
            .classification(key, list(LABELS.values()))
        )
        schema.relations(["action targets device"])
        data = model.extract(text, schema)
        return {v: k for k, v in LABELS.items()}.get(data[key], "none"), data

    return predict


def generative(name, root):
    import atexit
    import socket
    import subprocess
    import urllib.request

    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    url = f"http://127.0.0.1:{port}"
    proc = subprocess.Popen(
        [
            os.getenv("LLAMA_SERVER", "llama-server"),
            "-m",
            str(next(root.glob("*.gguf"))),
            "-ngl",
            "0",
            "-t",
            "4",
            "-tb",
            "4",
            "-c",
            "2048",
            "-np",
            "1",
            "--port",
            str(port),
            "--host",
            "127.0.0.1",
            "--jinja",
            "--reasoning",
            "off",
            "--no-webui",
        ],
        stdout=sys.stderr,
    )

    def stop():
        proc.terminate()
        proc.wait(timeout=15)

    atexit.register(stop)
    for _ in range(300):
        if proc.poll() is not None:
            raise RuntimeError("llama-server stopped")
        try:
            with urllib.request.urlopen(url + "/health", timeout=2):
                break
        except OSError:
            time.sleep(0.1)
    else:
        raise TimeoutError("llama-server startup")

    def predict(text, device):
        schema = {
            "type": "object",
            "properties": {"action": {"type": "string", "enum": list(LABELS)}},
            "required": ["action"],
            "additionalProperties": False,
        }
        payload = {
            "messages": [
                {
                    "role": "user",
                    "content": f"{question(device)}\nOptions: {json.dumps(LABELS)}\nRequest: {text}\nReturn JSON with action key.",
                }
            ],
            "temperature": 0,
            "seed": 42,
            "max_tokens": 48,
            "response_format": {"type": "json_object", "schema": schema},
            "chat_template_kwargs": {"enable_thinking": False},
        }
        req = urllib.request.Request(
            url + "/v1/chat/completions",
            json.dumps(payload).encode(),
            {"Content-Type": "application/json"},
        )
        with urllib.request.urlopen(req, timeout=60) as response:
            raw = json.load(response)["choices"][0]["message"]["content"]
        action = json.loads(raw)["action"]
        assert action in LABELS
        return action, raw

    return predict


if __name__ == "__main__":
    name = sys.argv[1]
    root = CACHE / name / PACKS[name][1]
    start = time.monotonic()
    if name == "gliner":
        predict = gliner(root)
    elif name in ("kai", "gliclass"):
        predict = encoder(name, root)
    else:
        predict = generative(name, root)
    out = {"load_ms": round(1000 * (time.monotonic() - start)), "rows": []}
    for text, *_ in json.loads(Path("cases.json").read_text()):
        start = time.monotonic()
        answers = {
            d: predict(text, d)
            for d in ("Atlas", "Vega")
            if d in text.replace(",", " ").split()
        }
        out["rows"].append(
            {"answers": answers, "ms": round(1000 * (time.monotonic() - start), 2)}
        )
    out["peak_mib"] = round(resource.getrusage(resource.RUSAGE_SELF).ru_maxrss / 1024)
    if name in ("botpsy", "lfm3"):
        import psutil

        out["peak_mib"] = (
            int(
                next(
                    x
                    for x in Path(f"/proc/{psutil.Process().children()[0].pid}/status")
                    .read_text()
                    .splitlines()
                    if x.startswith("VmHWM:")
                ).split()[1]
            )
            // 1024
        )
    print(json.dumps(out))
