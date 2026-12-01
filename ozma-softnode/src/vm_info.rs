//! VM metadata types shared across discovery backends.

/// A single display output on a VM.
#[derive(Debug, Clone)]
pub struct VMDisplayOutput {
    pub index: usize,
    /// "dbus", "vnc", "ivshmem", "agent"
    pub source_type: String,
    #[allow(dead_code)]
    pub vnc_port: u16,
    #[allow(dead_code)]
    pub dbus_console: usize,
    #[allow(dead_code)]
    pub ivshmem_path: String,
    pub resolution: (u32, u32),
    pub capture_source_id: String,
}

impl VMDisplayOutput {
    #[allow(dead_code)]
    pub fn new(index: usize) -> Self {
        Self {
            index,
            source_type: "dbus".into(),
            vnc_port: 0,
            dbus_console: 0,
            ivshmem_path: String::new(),
            // Unknown until a discovery source reports measured geometry.
            resolution: (0, 0),
            capture_source_id: String::new(),
        }
    }
}

/// Discovered VM metadata.
#[derive(Debug, Clone)]
pub struct VMInfo {
    pub name: String,
    pub vm_id: String,
    /// Domain name when discovered through libvirt, for backend-aware power.
    pub libvirt_domain: Option<String>,
    /// Control QMP socket. Empty means discovery could not prove one exists;
    /// the supervisor must not fabricate a path.
    pub qmp_path: String,
    /// Dedicated QMP input socket, when a discovery backend can prove one
    /// exists. Most libvirt/Proxmox domains expose only a control socket.
    pub qmp_input_path: Option<String>,
    pub vnc_port: u16,
    pub vnc_host: String,
    #[allow(dead_code)]
    pub state: String,
    #[allow(dead_code)]
    pub pid: u32,
    pub has_guest_agent: bool,
    /// "windows", "linux", "" (unknown)
    pub guest_os: String,
    pub has_gpu_passthrough: bool,
    /// Host PCI BDFs explicitly exposed as passthrough devices by discovery.
    pub pci_devices: Vec<String>,
    pub displays: Vec<VMDisplayOutput>,
}

impl VMInfo {
    pub fn new(name: impl Into<String>) -> Self {
        let name = name.into();
        let vm_id = name.clone();
        Self {
            name,
            vm_id,
            libvirt_domain: None,
            qmp_path: String::new(),
            qmp_input_path: None,
            vnc_port: 0,
            vnc_host: "127.0.0.1".into(),
            state: "running".into(),
            pid: 0,
            has_guest_agent: false,
            guest_os: String::new(),
            has_gpu_passthrough: false,
            pci_devices: Vec::new(),
            displays: Vec::new(),
        }
    }
}
