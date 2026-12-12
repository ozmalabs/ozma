// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use ozma_device_ir::{BusBinding, Expr, Step};
use serde_json::{from_value, Value};

#[test]
fn sdk_shape_vectors_decode_as_specified() {
    let vectors: Vec<Value> = serde_json::from_str(include_str!(
        "../../sdk/conformance/golden/device-ir-shapes.json"
    ))
    .unwrap();
    for case in vectors {
        let input = case["input"].clone();
        let accepted = match case["shape"].as_str().unwrap() {
            "bus" => from_value::<BusBinding>(input).is_ok(),
            "step" => from_value::<Step>(input).is_ok(),
            "expr" => from_value::<Expr>(input).is_ok(),
            other => panic!("unknown shape: {other}"),
        };
        assert_eq!(Some(accepted), case["valid"].as_bool(), "{case}");
    }
}
