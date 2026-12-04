#!/usr/bin/env python3
"""Install and set up UniFi OS Server in an ozma-lab VM, without a Ubiquiti account.

  uos_setup.py install NAME INSTALLER    run the vendor installer in the VM
  uos_setup.py setup NAME --accept-ubiquiti-terms
                                         drive the local-only setup wizard

The setup step accepts Ubiquiti's Terms of Service and Privacy Policy, so it
refuses to run unless --accept-ubiquiti-terms is given. The console password is
generated and stored only in <lab dir>/uos-password (mode 600).
"""
import argparse
import secrets
import subprocess
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
import netlab  # noqa: E402

WIZARD_NAME = "ozma-lab-uos"
PORT = 11443


def ssh(name, cmd, check=True):
    short = name
    r = subprocess.run([sys.executable, str(Path(netlab.__file__)), "ssh", short, "--", cmd],
                       capture_output=True, text=True)
    if check and r.returncode:
        sys.exit(f"ssh failed: {(r.stderr or r.stdout).strip()[-300:]}")
    return r.stdout


def install(short, installer):
    netlab.sh(sys.executable, str(Path(netlab.__file__)), "put", short, installer, "/tmp/uosserver-installer")
    ssh(short, "sudo DEBIAN_FRONTEND=noninteractive apt-get install -y -qq podman slirp4netns qemu-guest-agent "
               ">/dev/null 2>&1; chmod +x /tmp/uosserver-installer; "
               "sudo nohup sh -c 'printf \"y\\n\" | /tmp/uosserver-installer' >/tmp/uos-install.log 2>&1 &")
    for _ in range(120):
        time.sleep(5)
        if "done" in ssh(short, "pgrep -f uosserver-installer >/dev/null && echo running || echo done"):
            break
    out = ssh(short, "systemctl is-active uosserver")
    if "active" not in out.split():
        sys.exit("uosserver is not active after install; see /tmp/uos-install.log in the VM")


def wait_api(ip, timeout=180):
    import ssl
    import urllib.request
    ctx = ssl._create_unverified_context()
    end = time.time() + timeout
    while time.time() < end:
        try:
            urllib.request.urlopen(f"https://{ip}:{PORT}/api/system", context=ctx, timeout=5)
            return
        except Exception:
            time.sleep(3)
    sys.exit("UniFi OS API did not come up")


def setup(short, accept):
    if not accept:
        sys.exit("refusing to accept Ubiquiti's terms without --accept-ubiquiti-terms")
    from playwright.sync_api import sync_playwright
    name, ip = netlab.need_ip(short)
    wait_api(ip)
    pw_file = netlab.paths(name)["dir"] / "uos-password"
    password = secrets.token_urlsafe(18) + "aA1"
    with sync_playwright() as p:
        b = p.chromium.launch()
        pg = b.new_context(ignore_https_errors=True).new_page()
        pg.goto(f"https://{ip}:{PORT}/", wait_until="networkidle", timeout=60000)
        pg.wait_for_selector("input[name=name]", timeout=30000)
        pg.fill("input[name=name]", WIZARD_NAME)
        pg.click("button:has-text('Next')")
        pg.click("button:has-text('Proceed Without a UI Account')", timeout=30000)
        pg.click("button:has-text('Continue Anyway')", timeout=30000)
        pg.wait_for_selector("input[name=localPassword]", timeout=30000)
        pw_file.write_text(password + "\n")
        pw_file.chmod(0o600)
        pg.fill("input[name=localPassword]", password)
        pg.fill("input[type=password] >> nth=1", password)
        pg.locator("input[name=tosAndEula]").first.check(force=True)
        pg.click("button:has-text('Finish')")
        pg.wait_for_timeout(8000)
        print("after-finish url:", pg.url.split(f":{PORT}")[1])
        print("after-finish text:", pg.inner_text("body")[:400].replace("\n", " | "))
        b.close()


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    i = sub.add_parser("install")
    i.add_argument("name")
    i.add_argument("installer")
    s = sub.add_parser("setup")
    s.add_argument("name")
    s.add_argument("--accept-ubiquiti-terms", action="store_true")
    a = ap.parse_args()
    if a.cmd == "install":
        install(a.name, a.installer)
    else:
        setup(a.name, a.accept_ubiquiti_terms)


if __name__ == "__main__":
    main()
