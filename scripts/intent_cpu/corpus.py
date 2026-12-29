"""Aggregate public English request text only. See research.md for attribution."""

import io
import json
import re
import statistics
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from urllib.request import Request, urlopen

import pyarrow.parquet as pq

HOME = "domdomegg/home-voice-commands"
REV = "57e2e217768c2f80cb70a2f377d4cd41bbe1578c"
SLURP = "8eb16545762be97ace75334109d73824217311f1"


class Remote(io.RawIOBase):
    """Seekable HTTP range reader so Arrow can skip the recording column."""

    def __init__(self, url, size):
        self.url, self.size, self.pos = url, size, 0

    def readable(self):
        return True

    def seekable(self):
        return True

    def tell(self):
        return self.pos

    def seek(self, offset, whence=0):
        self.pos = (0, self.pos, self.size)[whence] + offset
        return self.pos

    def read(self, size=-1):
        end = self.size if size < 0 else min(self.pos + size, self.size)
        if end <= self.pos:
            return b""
        span = f"{self.pos}-{end - 1}"
        with urlopen(
            Request(self.url, headers={"Range": f"bytes={span}"}), timeout=60
        ) as r:
            if r.headers.get("Content-Range") != f"bytes {span}/{self.size}":
                raise ValueError(r.headers.get("Content-Range"))
            data = r.read()
        self.pos += len(data)
        return data


def home_file(file):
    url = f"https://huggingface.co/datasets/{HOME}/resolve/{REV}/{file['rfilename']}"
    reader = pq.ParquetFile(Remote(url, file["size"]), pre_buffer=False)
    return reader.read(
        columns=["text", "subset", "phrase_id", "is_best_mic"], use_threads=False
    ).to_pylist()


def stats(texts):
    words = [re.findall(r"[\w']+", s.lower()) for s in texts]
    words = [w for w in words if w]
    return {
        "n": len(words),
        "unique": len({tuple(w) for w in words}),
        "median_words": statistics.median(map(len, words)),
        "at_most_four": sum(len(w) <= 4 for w in words),
        "please": sum("please" in w for w in words),
        "pronoun": sum(
            bool(set(w) & {"it", "that", "this", "them", "here", "there"})
            for w in words
        ),
        "and_while_but_then": sum(
            bool(set(w) & {"and", "while", "but", "then"}) for w in words
        ),
        "from_and_to": sum("from" in w and "to" in w for w in words),
        "top_openers": Counter(w[0] for w in words).most_common(8),
    }


def collect():
    with urlopen(
        f"https://huggingface.co/api/datasets/{HOME}/revision/{REV}?blobs=true",
        timeout=30,
    ) as r:
        files = [
            x for x in json.load(r)["siblings"] if x["rfilename"].endswith(".parquet")
        ]
    with ThreadPoolExecutor(5) as pool:
        rows = [
            row
            for batch in pool.map(home_file, files)
            for row in batch
            if row["is_best_mic"]
        ]
    assert len(rows) == len({r["phrase_id"] for r in rows})
    with urlopen(
        f"https://raw.githubusercontent.com/pswietojanski/slurp/{SLURP}/dataset/slurp/test.jsonl",
        timeout=30,
    ) as r:
        tests = [json.loads(line) for line in r]
    selected = [r for r in tests if r["scenario"] in ("audio", "iot", "play")]
    groups = {
        k: [r["text"] for r in rows if r["subset"] == k] for k in ("live", "guided")
    }
    groups["slurp_test"] = [r["sentence"] for r in tests]
    groups["slurp_device"] = [r["sentence"] for r in selected]
    return groups, selected


def turns():
    revision = "d92cb6af3005f1dc09c39e75e7daf4a04905e00b"
    url = f"https://raw.githubusercontent.com/google-research-datasets/Taskmaster/{revision}/TM-2-2020/data/music.json"
    with urlopen(url, timeout=60) as data:
        dialogs = json.load(data)
    first = []
    later = []
    for dialog in dialogs:
        users = [u["text"] for u in dialog["utterances"] if u["speaker"] == "USER"]
        if users:
            first.append(users[0])
            later.extend(users[1:])
    return {"dialogs": len(dialogs), "first": stats(first), "later": stats(later)}


if __name__ == "__main__":
    groups, selected = collect()
    result = {key: stats(texts) for key, texts in groups.items()}
    result["intents"] = Counter(r["intent"] for r in selected)
    print(result)
    Path("corpus_counts.json").write_text(json.dumps(result, indent=2) + "\n")
    Path("turn_counts.json").write_text(json.dumps(turns(), indent=2) + "\n")
