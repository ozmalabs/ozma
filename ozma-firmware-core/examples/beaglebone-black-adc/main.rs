// SPDX-License-Identifier: AGPL-3.0-only
mod hal;

use hal::{BoneBlackAdc, CAPABILITY};
use ozma_device_ir::{Value, DEVICE_RUNTIME_ABI};
use ozma_firmware_core::{
    CompositionPolicy, CoreManifestEntry, FeatureModule, FirmwareCore, FirmwareHal,
    FirmwareManifestV1, FirmwarePayloads, HalManifestEntry, ModuleManifestEntry, ModulePayload,
    OzmaIrFeatureModule,
};
use sha2::{Digest, Sha256};
use std::error::Error;
use std::path::Path;

const MODULE_ID: &str = "iio-analog-input";
const MODULE: &[u8] = include_bytes!("../../../examples/device/adc-input.device.json");
const CORE_ABI: u32 = 1;
const VERSION: &str = env!("CARGO_PKG_VERSION");

// Exact source payloads for this statically linked composition preflight.
// The manifest is not a signature or digest of the resulting executable.
fn payloads() -> FirmwarePayloads {
    FirmwarePayloads {
        core: [
            include_bytes!("../../src/lib.rs").as_slice(),
            include_bytes!("../../src/ozma_ir.rs").as_slice(),
            include_bytes!("../../src/signing.rs").as_slice(),
        ]
        .concat(),
        hal: include_bytes!("hal.rs").to_vec(),
        modules: [(
            MODULE_ID.into(),
            ModulePayload {
                artifact: MODULE.to_vec(),
                source_ir: None,
            },
        )]
        .into(),
    }
}

fn manifest(payloads: &FirmwarePayloads) -> FirmwareManifestV1 {
    let target = hal::target();
    FirmwareManifestV1 {
        format_version: 1,
        target: target.clone(),
        core: CoreManifestEntry {
            id: "ozma-reference-core".into(),
            version: VERSION.into(),
            core_abi: CORE_ABI,
            artifact_sha256: format!("{:x}", Sha256::digest(&payloads.core)),
        },
        hal: HalManifestEntry {
            id: "beaglebone-black-ain0".into(),
            version: VERSION.into(),
            hal_abi: 1,
            target,
            capabilities: vec![CAPABILITY.into()],
            artifact_sha256: format!("{:x}", Sha256::digest(&payloads.hal)),
        },
        modules: vec![ModuleManifestEntry::OzmaIr {
            id: MODULE_ID.into(),
            version: "1".into(),
            required_capabilities: vec![CAPABILITY.into()],
            artifact_sha256: format!(
                "{:x}",
                Sha256::digest(&payloads.modules[MODULE_ID].artifact)
            ),
            device_ir_abi: DEVICE_RUNTIME_ABI,
        }],
    }
}

struct ReportAdc(OzmaIrFeatureModule);

impl FeatureModule for ReportAdc {
    fn id(&self) -> &str {
        self.0.id()
    }

    fn runtime_abi(&self) -> u32 {
        self.0.runtime_abi()
    }

    fn required_capabilities(&self) -> &[String] {
        self.0.required_capabilities()
    }

    fn initialize(&mut self, hal: &mut dyn FirmwareHal) -> Result<(), String> {
        self.0.initialize(hal)
    }

    fn step(&mut self, hal: &mut dyn FirmwareHal) -> Result<(), String> {
        self.0.step(hal)?;
        let Some(Value::Integer(raw)) = self.0.values().get("raw") else {
            return Err("ADC profile did not emit an integer raw sample".into());
        };
        if self.0.values().len() != 1 {
            return Err("ADC profile emitted extra values".into());
        }
        println!("{{\"raw\":{raw}}}");
        Ok(())
    }
}

fn run(
    hal: &mut BoneBlackAdc,
    payloads: &FirmwarePayloads,
    manifest: &FirmwareManifestV1,
    grant_adc: bool,
) -> Result<(), Box<dyn Error>> {
    if !hal.capabilities().contains(CAPABILITY) {
        return Err("AM335x AIN0 unavailable; HAL capability adc.read is missing".into());
    }
    let module = OzmaIrFeatureModule::from_json(
        &payloads.modules[MODULE_ID].artifact,
        DEVICE_RUNTIME_ABI,
        &[CAPABILITY.into()],
    )?;
    let policy = CompositionPolicy {
        target: hal::target(),
        core_abi: CORE_ABI,
        supported_core_abis: [CORE_ABI].into(),
        supported_hal_abis: [1].into(),
        supported_module_abis: [DEVICE_RUNTIME_ABI].into(),
        supported_device_ir_abis: [DEVICE_RUNTIME_ABI].into(),
        granted_capabilities: grant_adc.then(|| CAPABILITY.into()).into_iter().collect(),
    };
    let mut core = FirmwareCore::from_manifest_json(
        policy,
        hal,
        &serde_json::to_vec(manifest)?,
        payloads,
        vec![Box::new(ReportAdc(module))],
    )?;
    core.start()?;
    core.step()?;
    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let payloads = payloads();
    let mut manifest = manifest(&payloads);
    let (sys, grant_adc) = match args.as_slice() {
        [flag] if flag == "--manifest" => {
            println!("{}", serde_json::to_string_pretty(&manifest)?);
            return Ok(());
        }
        [flag] if flag == "--board-rev-c" => (Path::new("/sys"), true),
        [flag, root] if flag == "--fixture" => (Path::new(root), true),
        [flag, root] if flag == "--fixture-denied" => (Path::new(root), false),
        [flag, root] if flag == "--fixture-incompatible" => {
            let ModuleManifestEntry::OzmaIr { device_ir_abi, .. } = &mut manifest.modules[0] else {
                unreachable!("ADC composition only registers Ozma IR");
            };
            *device_ir_abi += 1;
            (Path::new(root), true)
        }
        _ => {
            return Err(
                "usage: beaglebone-black-adc --manifest | --board-rev-c | --fixture SYSFS_ROOT"
                    .into(),
            )
        }
    };
    run(
        &mut BoneBlackAdc::discover(sys)?,
        &payloads,
        &manifest,
        grant_adc,
    )
}
