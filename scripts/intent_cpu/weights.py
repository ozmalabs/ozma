"""Fetch only pinned data files, outside the checkout."""

import hashlib
import json
import os
import shutil
import sys
import urllib.request
from pathlib import Path

CACHE = Path(os.environ.get("INTENT_CACHE", "/tmp/opencode/intent-weights"))
PACKS = {
    "gliner": (
        "fastino/gliner2.5-small-v1",
        "b5d42bf7dc7d01c40304ae4ed43c2f13c325a75b",
        [
            "config.json",
            "encoder_config/config.json",
            "tokenizer.json",
            "tokenizer_config.json",
            "model.safetensors",
        ],
    ),
    "kai": (
        "onnx-community/Decision-2.0-Kai-0.6B-ONNX",
        "13ab55013ab1828d5dea3b716ee4d6229faf3fde",
        [
            "tokenizer.json",
            "onnx/model_quantized.onnx",
            "onnx/model_quantized.onnx_data",
        ],
    ),
    "gliclass": (
        "knowledgator/gliclass-v4-edge",
        "885af1af8a07edf4ed34df83ca0d995ed8201283",
        ["onnx/tokenizer.json", "onnx/model_q8.onnx"],
    ),
    "botpsy": (
        "qvac/BotPsy-0.8B-GGUFs",
        "17bb36aa29c58fcde8e321aaaad3f2f7372aa655",
        ["botpsy-0.8b-q4_k_m-imat.gguf"],
    ),
    "lfm3": (
        "LiquidAI/LFM3-1.7B-GGUF",
        "cd0c74c575b5c416f3011b5b4c298077f26ca8c2",
        ["LFM3-1.7B-QAD-Q4_0.gguf"],
    ),
}


def fetch(name):
    repo, rev, files = PACKS[name]
    root = CACHE / name / rev
    manifest = root / "manifest.json"
    root.mkdir(parents=True, exist_ok=True)
    if not manifest.exists():
        with urllib.request.urlopen(
            f"https://huggingface.co/api/models/{repo}/revision/{rev}?blobs=true",
            timeout=60,
        ) as response:
            data = json.load(response)
        if data["sha"] != rev:
            raise ValueError("unexpected revision")
        manifest.write_text(json.dumps(data))
    entries = {x["rfilename"]: x for x in json.loads(manifest.read_text())["siblings"]}
    for file in files:
        entry = entries[file]
        dst = root / file
        dst.parent.mkdir(parents=True, exist_ok=True)
        tmp = dst if dst.exists() else dst.with_suffix(".partial")
        if not dst.exists():
            with (
                urllib.request.urlopen(
                    f"https://huggingface.co/{repo}/resolve/{rev}/{file}", timeout=120
                ) as r,
                tmp.open("wb") as f,
            ):
                shutil.copyfileobj(r, f)
        if "lfs" in entry:
            with tmp.open("rb") as f:
                valid = (
                    hashlib.file_digest(f, "sha256").hexdigest()
                    == entry["lfs"]["sha256"]
                )
        else:
            valid = (
                hashlib.sha1(
                    f"blob {entry['size']}\0".encode() + tmp.read_bytes()
                ).hexdigest()
                == entry["blobId"]
            )
        if not valid or tmp.stat().st_size != entry["size"]:
            raise ValueError(file)
        tmp.replace(dst)
    return root


if __name__ == "__main__":
    print(fetch(sys.argv[1]))
