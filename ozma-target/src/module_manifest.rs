//! Data-only kernel module requirement reporting. This does not inspect, package,
//! or load modules on a target.

use serde::{Deserialize, Serialize};

use crate::catalog::HardwareSpec;

/// Scope in which repository evidence mentions a module.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModuleScope {
    /// Installer configuration intended for Ozma runtime systems.
    ProductionInstaller,
    /// Development-only Alpine RISC-V kernel build harness.
    DevHarness,
    /// Requirement inferred from target capability, not proof of packaging/loading.
    TargetRequirement,
}

/// How the module is treated in the referenced evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModuleDisposition {
    Required,
    Conditional,
    Unknown,
}

/// A module mention with evidence scope; it makes no installed/loaded claim.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleEntry {
    pub name: String,
    pub disposition: ModuleDisposition,
    pub scope: ModuleScope,
    /// Repository path or reason for the entry.
    pub provenance: String,
}

/// Data-only view of module requirements/evidence for a hardware target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KernelModuleManifest {
    pub target_id: String,
    pub profile: String,
    pub modules: Vec<ModuleEntry>,
    /// Scope whose requirements have not been established by available evidence.
    pub unknown_scopes: Vec<String>,
}

/// Returns conservative requirements without claiming modules are packaged or loaded.
pub fn kernel_module_manifest(target: &HardwareSpec) -> KernelModuleManifest {
    let mut modules = Vec::new();
    let mut unknown_scopes = vec!["target kernel packaging and runtime load state".into()];

    if target.os == "linux" {
        modules.push(ModuleEntry {
            name: "uinput".into(),
            disposition: ModuleDisposition::Required,
            scope: ModuleScope::ProductionInstaller,
            provenance: "scripts/system/modules-load/ozma-node.conf.in (Linux only)".into(),
        });
    } else {
        unknown_scopes.push("kernel modules are not applicable to non-Linux targets".into());
    }

    if target.usb_otg_udc {
        modules.push(ModuleEntry {
            name: "libcomposite".into(),
            disposition: ModuleDisposition::Conditional,
            scope: ModuleScope::ProductionInstaller,
            provenance: "scripts/system/modules-load/ozma-node.conf.in (@USB_GADGET_MODULE@)"
                .into(),
        });
        modules.push(ModuleEntry {
            name: "USB gadget stack".into(),
            disposition: ModuleDisposition::Required,
            scope: ModuleScope::TargetRequirement,
            provenance: "HardwareSpec.usb_otg_udc indicates gadget capability; exact target-kernel module names/configuration unknown".into(),
        });
    }

    // The RISC-V gadget list in dev/kernel-build applies to the development
    // VM kernel, not to every riscv64 HardwareSpec. Keep that inventory out
    // of a target-specific manifest until the target explicitly identifies
    // that kernel build.
    unknown_scopes.push("target-specific dev-harness kernel module mapping".into());
    if target.arch == "riscv64" && target.os == "linux" {
        unknown_scopes.push(
            "Alpine RISC-V production kernel modules (base config disables USB_GADGET)".into(),
        );
    }

    KernelModuleManifest {
        target_id: target.id.clone(),
        profile: target.default_profile.clone(),
        modules,
        unknown_scopes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::builtin_profiles;

    #[test]
    fn target_manifest_does_not_apply_dev_harness_modules_to_all_riscv_targets() {
        let target = builtin_profiles()
            .into_iter()
            .find(|t| t.id == "nanokvm-riscv64")
            .unwrap();
        let manifest = kernel_module_manifest(&target);
        assert!(manifest
            .modules
            .iter()
            .any(|m| m.name == "uinput" && m.scope == ModuleScope::ProductionInstaller));
        assert!(manifest
            .modules
            .iter()
            .any(|m| m.name == "libcomposite" && m.disposition == ModuleDisposition::Conditional));
        assert!(manifest
            .unknown_scopes
            .iter()
            .any(|s| s.contains("production kernel")));
        assert!(manifest
            .unknown_scopes
            .iter()
            .any(|s| s.contains("dev-harness")));
        assert!(!manifest
            .modules
            .iter()
            .any(|m| m.scope == ModuleScope::DevHarness));
        assert!(!manifest.modules.iter().any(|m| m.name == "ozma-node"));
    }

    #[test]
    fn target_without_udc_does_not_get_gadget_requirements() {
        let target = builtin_profiles()
            .into_iter()
            .find(|t| t.id == "rpi3-arm64")
            .unwrap();
        let manifest = kernel_module_manifest(&target);
        assert!(!manifest
            .modules
            .iter()
            .any(|m| m.name == "libcomposite" || m.name == "USB gadget stack"));
    }

    #[test]
    fn non_linux_target_does_not_report_linux_installer_modules() {
        let mut target = crate::catalog::builtin_profiles()
            .into_iter()
            .find(|t| t.id == "macos-arm64")
            .unwrap();
        target.os = "macos".into();
        let manifest = kernel_module_manifest(&target);
        assert!(manifest.modules.is_empty());
        assert!(manifest
            .unknown_scopes
            .iter()
            .any(|s| s.contains("non-Linux")));
    }
}
