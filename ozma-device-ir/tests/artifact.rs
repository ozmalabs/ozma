// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use ozma_device_ir::*;

fn definition() -> DeviceSpec {
    let provenance = Provenance {
        source: "test datasheet".into(),
        revision: None,
        references: vec![SourceRef {
            locator: "p. 1".into(),
            confidence: Confidence::Datasheet,
        }],
    };
    DeviceSpec {
        ir_version: IR_VERSION,
        id: "test_device".into(),
        name: "Test device".into(),
        provenance: provenance.clone(),
        buses: vec![BusBinding {
            id: "bus0".into(),
            bus: Bus::I2c {
                address: 0x40,
                ten_bit: false,
            },
        }],
        program: Program {
            init: vec![],
            sample: vec![Step::Emit {
                output: "value".into(),
                value: Expr::Const { value: 1 },
            }],
            controls: Default::default(),
        },
        planning: PlanningReference::default(),
        firmware: Default::default(),
        evidence: vec![],
        outputs: vec![Output {
            id: "value".into(),
            kind: OutputKind::Sensor,
            unit: "raw".into(),
            decimal_places: 0,
            range: None,
            provenance,
        }],
        limits: ProgramLimits::default(),
    }
}

#[test]
fn artifact_compiles_and_decodes_with_abi_and_digest() {
    let bytes = compile(&definition()).unwrap();
    let artifact = decode_artifact(&bytes).unwrap();
    assert_eq!(artifact.runtime_abi, DEVICE_RUNTIME_ABI);
    assert_eq!(artifact.spec, definition());
}

#[test]
fn artifact_rejects_tampered_spec_and_incompatible_abi() {
    let bytes = compile(&definition()).unwrap();
    let mut json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    json["spec"]["name"] = "tampered".into();
    let tampered = serde_json::to_vec(&json).unwrap();
    assert!(matches!(
        decode_artifact(&tampered),
        Err(ArtifactError::DigestMismatch)
    ));

    json["runtime_abi"] = (DEVICE_RUNTIME_ABI + 1).into();
    let incompatible = serde_json::to_vec(&json).unwrap();
    assert!(matches!(
        decode_artifact(&incompatible),
        Err(ArtifactError::RuntimeAbi { .. })
    ));

    json["runtime_abi"] = 3.into();
    let prior_abi = serde_json::to_vec(&json).unwrap();
    assert!(matches!(
        decode_artifact(&prior_abi),
        Err(ArtifactError::RuntimeAbi {
            found: 3,
            expected: DEVICE_RUNTIME_ABI
        })
    ));
}
