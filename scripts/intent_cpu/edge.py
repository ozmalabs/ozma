"""Local CPU GLiNER classification only. No Torch, transformers or download at runtime."""

import os
import re
from pathlib import Path

from models import LABELS

PACK = Path(os.environ.get("INTENT_EDGE", "/tmp/opencode/intent-edge"))


def encode(tok, text, device):
    parts = ["(", "[P]", f"operation for {device}", "("]
    for name in LABELS.values():
        parts.extend(["[L]", name])
    parts.extend([")", ")", "[SEP_TEXT]"])
    if not text.endswith((".", "!", "?")):
        text += "."
    parts.extend(re.findall(r"\w+(?:-\w+)*|\S", text.lower()))
    ids = []
    positions = []
    for part in parts:
        if part == "[L]":
            positions.append(len(ids))
        ids.extend(tok.encode(part, add_special_tokens=False).ids)
    if len(ids) > 128 or len(positions) != len(LABELS):
        raise ValueError("unsupported classification input")
    return ids, positions


class Edge:
    def __init__(self, variant="embed"):
        import onnxruntime as ort
        from tokenizers import Tokenizer

        self.tok = Tokenizer.from_file(str(PACK / "tokenizer.json"))
        options = ort.SessionOptions()
        options.intra_op_num_threads = 4
        self.session = ort.InferenceSession(
            str(PACK / f"{variant}.onnx"), options, providers=["CPUExecutionProvider"]
        )

    def predict(self, text, device):
        import numpy as np

        ids, pos = encode(self.tok, text, device)
        feed = {
            "ids": np.array([ids], dtype=np.int64),
            "positions": np.array(pos, dtype=np.int64),
        }
        logits = self.session.run(None, feed)[0].reshape(-1)
        if len(logits) != len(LABELS) or not np.isfinite(logits).all():
            raise ValueError("invalid logits")
        return list(LABELS)[logits.argmax()], logits
