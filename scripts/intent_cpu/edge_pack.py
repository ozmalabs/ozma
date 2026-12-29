"""Bundle the compact research model and its runtime data, without test fixtures."""

import hashlib
import json
import zipfile
from pathlib import Path

from edge import PACK
from weights import PACKS


def package():
    repo, rev, _ = PACKS["gliner"]
    names = ["compact.onnx", "tokenizer.json", "labels.json"]
    license_path = Path("/usr/share/common-licenses/Apache-2.0")
    license_text = license_path.read_text()
    if (
        "Apache License" not in license_text
        or "END OF TERMS AND CONDITIONS" not in license_text
    ):
        raise ValueError("Apache license text required")
    manifest = {
        "source": f"https://huggingface.co/{repo}/tree/{rev}",
        "license": "Apache-2.0",
        "changes": "GLiNER2.5 Small classification path exported to ONNX; quantized Gather and FP16 storage for large FP32 tensors. English routing labels added.",
        "usage": "Offline evaluation only. Requires host tokenizer formatting, ONNX Runtime and independent routing validation.",
        "sha256": {
            n: hashlib.sha256((PACK / n).read_bytes()).hexdigest() for n in names
        },
    }
    path = PACK / "ozma-gliner-compact.zip"
    with zipfile.ZipFile(path, "w") as out:

        def add(name, data):
            out.writestr(
                zipfile.ZipInfo(name),
                data,
                compress_type=zipfile.ZIP_DEFLATED,
                compresslevel=1,
            )

        for n in names:
            add(n, (PACK / n).read_bytes())
        add("manifest.json", json.dumps(manifest, indent=2))
        add("LICENSE", license_text)
    with zipfile.ZipFile(path) as check:
        for name, digest in manifest["sha256"].items():
            if hashlib.sha256(check.read(name)).hexdigest() != digest:
                raise ValueError(name)
    print(path, path.stat().st_size, hashlib.sha256(path.read_bytes()).hexdigest())


if __name__ == "__main__":
    package()
