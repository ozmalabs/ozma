"""Build the classification subgraph and reference traces offline after fetching weights."""

import json
import shutil
from pathlib import Path

import torch
from edge import PACK, encode
from gliner2 import AutoExtractor
from models import LABELS
from onnxruntime.quantization import QuantType, quantize_dynamic
from tokenizers import Tokenizer
from weights import fetch


def half_storage(source="fp32", dest="half"):
    import onnx
    from onnx import TensorProto, helper, numpy_helper

    graph = onnx.load(PACK / f"{source}.onnx")
    casts = []
    for w in graph.graph.initializer:
        if w.data_type == TensorProto.FLOAT and len(w.raw_data) > 4096:
            original = w.name
            w.CopyFrom(
                numpy_helper.from_array(
                    numpy_helper.to_array(w).astype("float16"), name=original + ".half"
                )
            )
            casts.append(
                helper.make_node("Cast", [w.name], [original], to=TensorProto.FLOAT)
            )
    for node in reversed(casts):
        graph.graph.node.insert(0, node)
    onnx.checker.check_model(graph)
    onnx.save(graph, PACK / f"{dest}.onnx")


class Classifier(torch.nn.Module):
    def __init__(self, model):
        super().__init__()
        self.encoder = model.encoder
        self.head = model.classifier

    def forward(self, ids, positions):
        h = self.encoder(input_ids=ids, attention_mask=torch.ones_like(ids))[0]
        return self.head(torch.index_select(h[0], 0, positions))


def main():
    PACK.mkdir(parents=True, exist_ok=True)
    (PACK / "labels.json").write_text(json.dumps(LABELS))
    root = fetch("gliner")
    model = AutoExtractor.from_pretrained(str(root), map_location="cpu").eval()
    shutil.copyfile(root / "tokenizer.json", PACK / "tokenizer.json")
    tok = Tokenizer.from_file(str(PACK / "tokenizer.json"))
    ids, pos = encode(tok, "Watch Atlas", "Atlas")
    torch.onnx.export(
        Classifier(model).eval(),
        (torch.tensor([ids]), torch.tensor(pos)),
        str(PACK / "fp32.onnx"),
        input_names=["ids", "positions"],
        output_names=["logits"],
        dynamic_axes={"ids": {1: "length"}},
        dynamo=False,
        opset_version=18,
    )
    quantize_dynamic(
        PACK / "fp32.onnx",
        PACK / "int8.onnx",
        weight_type=QuantType.QInt8,
        op_types_to_quantize=["MatMul", "Gather"],
        per_channel=True,
    )
    quantize_dynamic(
        PACK / "fp32.onnx",
        PACK / "embed.onnx",
        weight_type=QuantType.QInt8,
        op_types_to_quantize=["Gather"],
        per_channel=True,
    )
    half_storage()
    half_storage("embed", "compact")
    reference = []
    captured = {}

    def capture(_module, _args, kwargs):
        captured["ids"] = kwargs["input_ids"][0].tolist()

    model.encoder.register_forward_pre_hook(capture, with_kwargs=True)
    for split, devices in [
        ("cases", ["Atlas", "Vega"]),
        ("validation", ["Cedar", "Iris"]),
    ]:
        for text, *_ in json.loads(Path(split + ".json").read_text()):
            for device in devices:
                if device not in text:
                    continue
                key = "operation for " + device
                result = model.classify_text(
                    text, {key: list(LABELS.values())}, include_confidence=True
                )[key]
                ids, _ = encode(tok, text, device)
                if ids != captured["ids"]:
                    raise ValueError((text, ids, captured["ids"]))
                reference.append(
                    [
                        text,
                        device,
                        list(LABELS)[list(LABELS.values()).index(result["label"])],
                        result["confidence"],
                    ]
                )
    (PACK / "reference.json").write_text(json.dumps(reference))


if __name__ == "__main__":
    main()
