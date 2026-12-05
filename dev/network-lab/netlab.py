#!/usr/bin/env python3
"""Disposable libvirt VMs for network-provider tests.

Every VM is built from a vendor image, joined to the libvirt `default` NAT only,
reached over SSH with a per-VM key, and destroyed by name. Nothing here touches
a VM whose name does not start with PREFIX.

  netlab.py fetch                      download and verify base images
  netlab.py up NAME [--mem MiB]        create and boot ozma-lab-NAME, print its IP
  netlab.py ssh NAME [-- CMD ...]      run CMD (or open a shell) in the VM
  netlab.py put NAME LOCAL REMOTE      copy a file into the VM
  netlab.py ip NAME                    print the VM's IP
  netlab.py down NAME                  graceful shutdown
  netlab.py destroy NAME               delete the VM and all its files
"""
import argparse
import hashlib
import os
import re
import shutil
import subprocess
import sys
import time
import urllib.request
from pathlib import Path

PREFIX = "ozma-lab-"
ROOT = Path(os.environ.get("OZMA_TESTING_DIR", "/applications/data/ozma-testing"))
CACHE = ROOT / "cache"
IMAGES = ROOT / "images"
STATE = ROOT / "lab"
UBUNTU = "https://cloud-images.ubuntu.com/noble/current/"
UBUNTU_IMG = "noble-server-cloudimg-amd64.img"
SSH_USER = "ubuntu"


def sh(*cmd, check=True, quiet=False):
    r = subprocess.run(cmd, capture_output=True, text=True)
    if check and r.returncode:
        sys.exit(f"{' '.join(cmd[:3])} failed: {(r.stderr or r.stdout).strip()[-400:]}")
    return r.stdout.strip()


def vm_name(short):
    if not re.fullmatch(r"[a-z0-9][a-z0-9-]{0,30}", short):
        sys.exit("name must be lowercase letters, digits and dashes")
    return PREFIX + short


def sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            h.update(block)
    return h.hexdigest()


def fetch_ubuntu():
    CACHE.mkdir(parents=True, exist_ok=True)
    dest = CACHE / UBUNTU_IMG
    sums = urllib.request.urlopen(UBUNTU + "SHA256SUMS", timeout=30).read().decode()
    want = next(l.split()[0] for l in sums.splitlines() if l.rstrip().endswith("*" + UBUNTU_IMG))
    if dest.exists() and sha256(dest) == want:
        return dest
    tmp = dest.with_suffix(".part")
    urllib.request.urlretrieve(UBUNTU + UBUNTU_IMG, tmp)
    if sha256(tmp) != want:
        tmp.unlink()
        sys.exit("ubuntu image checksum mismatch")
    tmp.rename(dest)
    return dest


def paths(name):
    d = STATE / name
    return {
        "dir": d,
        "key": d / "key",
        "known": d / "known_hosts",
        "seed": IMAGES / f"{name}-seed.iso",
        "disk": IMAGES / f"{name}.qcow2",
    }


def seed_iso(name, p):
    pub = Path(str(p["key"]) + ".pub").read_text().strip()
    d = p["dir"] / "seed"
    d.mkdir(exist_ok=True)
    (d / "user-data").write_text(
        "#cloud-config\n"
        f"hostname: {name}\n"
        "ssh_pwauth: false\n"
        "package_update: false\n"
        "users:\n"
        f"  - name: {SSH_USER}\n"
        "    sudo: ALL=(ALL) NOPASSWD:ALL\n"
        "    shell: /bin/bash\n"
        f"    ssh_authorized_keys: [\"{pub}\"]\n"
    )
    (d / "meta-data").write_text(f"instance-id: {name}-1\nlocal-hostname: {name}\n")
    (d / "network-config").write_text(
        "version: 2\nethernets:\n  nic:\n    match:\n      name: \"e*\"\n    dhcp4: true\n"
    )
    sh("genisoimage", "-quiet", "-output", str(p["seed"]), "-volid", "cidata", "-joliet", "-rock",
       *(str(d / f) for f in ("user-data", "meta-data", "network-config")))


def up(short, mem, disk_gb):
    name = vm_name(short)
    if sh("virsh", "dominfo", name, check=False):
        sys.exit(f"{name} already exists; destroy it first")
    base = fetch_ubuntu()
    p = paths(name)
    p["dir"].mkdir(parents=True, exist_ok=True)
    os.chmod(p["dir"], 0o700)
    sh("ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", str(p["key"]), "-C", name)
    seed_iso(name, p)
    sh("qemu-img", "create", "-q", "-f", "qcow2", "-b", str(base), "-F", "qcow2", str(p["disk"]), f"{disk_gb}G")
    xml = sh("virt-install", "--name", name, "--memory", str(mem), "--vcpus", "2", "--cpu", "host-passthrough",
             "--os-variant", "ubuntu24.04", "--import",
             "--disk", f"path={p['disk']},format=qcow2,bus=virtio",
             "--disk", f"path={p['seed']},device=cdrom,bus=sata",
             "--network", "network=default,model=virtio",
             "--graphics", "none", "--noautoconsole", "--print-xml")
    (p["dir"] / "domain.xml").write_text(xml)
    sh("virsh", "define", str(p["dir"] / "domain.xml"))
    sh("virsh", "start", name)
    ip = wait_ip(name)
    wait_ssh(name, ip)
    print(ip)


def ip_of(name):
    out = sh("virsh", "domifaddr", name, "--source", "lease", check=False)
    m = re.search(r"ipv4\s+(\d+\.\d+\.\d+\.\d+)/", out)
    return m.group(1) if m else None


def wait_ip(name, timeout=180):
    end = time.time() + timeout
    while time.time() < end:
        if ip := ip_of(name):
            return ip
        time.sleep(3)
    sys.exit(f"{name} got no DHCP lease in {timeout}s")


def ssh_base(name, ip):
    p = paths(name)
    return ["-i", str(p["key"]), "-o", f"UserKnownHostsFile={p['known']}", "-o", "StrictHostKeyChecking=accept-new",
            "-o", "IdentitiesOnly=yes", "-o", "ConnectTimeout=5", "-o", "LogLevel=ERROR"]


def wait_ssh(name, ip, timeout=240):
    end = time.time() + timeout
    while time.time() < end:
        r = subprocess.run(["ssh", *ssh_base(name, ip), f"{SSH_USER}@{ip}", "true"], capture_output=True)
        if r.returncode == 0:
            return
        time.sleep(4)
    sys.exit(f"{name}: ssh not ready in {timeout}s")


def need_ip(short):
    name = vm_name(short)
    ip = ip_of(name)
    if not ip:
        sys.exit(f"{name} has no lease; is it running?")
    return name, ip


def cmd_ssh(short, cmd):
    name, ip = need_ip(short)
    sys.exit(subprocess.run(["ssh", *ssh_base(name, ip), f"{SSH_USER}@{ip}", *cmd]).returncode)


def cmd_put(short, local, remote):
    name, ip = need_ip(short)
    sys.exit(subprocess.run(["scp", "-q", *ssh_base(name, ip), local, f"{SSH_USER}@{ip}:{remote}"]).returncode)


def down(short):
    name = vm_name(short)
    sh("virsh", "shutdown", name, check=False)
    for _ in range(40):
        if "shut off" in sh("virsh", "domstate", name, check=False):
            return
        time.sleep(3)
    sys.exit(f"{name} did not shut down in 120s; not forcing it off")


def destroy(short):
    name = vm_name(short)
    if "running" in sh("virsh", "domstate", name, check=False):
        sh("virsh", "destroy", name)
    sh("virsh", "undefine", name, "--nvram", check=False)
    p = paths(name)
    p["disk"].unlink(missing_ok=True)
    p["seed"].unlink(missing_ok=True)
    shutil.rmtree(p["dir"], ignore_errors=True)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    sub.add_parser("fetch")
    u = sub.add_parser("up")
    u.add_argument("name")
    u.add_argument("--mem", type=int, default=4096)
    u.add_argument("--disk-gb", type=int, default=30)
    for c in ("ip", "down", "destroy"):
        sub.add_parser(c).add_argument("name")
    s = sub.add_parser("ssh")
    s.add_argument("name")
    s.add_argument("rest", nargs=argparse.REMAINDER)
    pt = sub.add_parser("put")
    pt.add_argument("name")
    pt.add_argument("local")
    pt.add_argument("remote")
    a = ap.parse_args()
    if a.cmd == "fetch":
        print(fetch_ubuntu())
    elif a.cmd == "up":
        up(a.name, a.mem, a.disk_gb)
    elif a.cmd == "ip":
        print(need_ip(a.name)[1])
    elif a.cmd == "ssh":
        cmd_ssh(a.name, [c for c in a.rest if c != "--"])
    elif a.cmd == "put":
        cmd_put(a.name, a.local, a.remote)
    elif a.cmd == "down":
        down(a.name)
    elif a.cmd == "destroy":
        destroy(a.name)


if __name__ == "__main__":
    main()
