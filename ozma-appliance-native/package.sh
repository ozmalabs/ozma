#!/bin/bash
# Local build only. Does not contact a TV or alter its launcher.
set -euo pipefail
cd "$(dirname "$0")"
target=armv7-unknown-linux-gnueabihf
export CARGO_TARGET_ARMV7_UNKNOWN_LINUX_GNUEABIHF_LINKER=${CARGO_TARGET_ARMV7_UNKNOWN_LINUX_GNUEABIHF_LINKER:-$PWD/arm-link.sh}
export CARGO_TARGET_DIR="$PWD/target"
export CC_armv7_unknown_linux_gnueabihf=${CC_armv7_unknown_linux_gnueabihf:-$PWD/arm-cc.sh}
origin=${1:?provide --local, WSS display URL and device ID, or paired HTTPS origin}
features=vidaa,network
archive=target/ozma-armv7.tar.gz
if [[ $origin == --node ]]; then
    [[ $# == 1 ]] || exit 2
    origin=--local
    archive=target/ozma-node-home-armv7.tar.gz
elif [[ $origin == --local ]]; then
    [[ $# == 1 ]] || { echo '--local takes no endpoint' >&2; exit 2; }
    features=vidaa
    archive=target/ozma-home-armv7.tar.gz
elif [[ ${OZMA_PORTABLE_KVMA:-0} == 1 ]]; then features+=,portable-kvma; fi
cargo build --locked --release --target "$target" --no-default-features --features "$features"
stage=$(mktemp -d "$CARGO_TARGET_DIR/pkg.XXXXXXXX")
install -Dm755 "target/$target/release/ozma-appliance-native" "$stage/bin/ozma"
python3 - "$stage/bin/ozma" <<'PY'
import re, subprocess, sys
elf = subprocess.check_output(['readelf','-l','-V',sys.argv[1]],text=True)
versions = [tuple(map(int, v.split('.'))) for v in re.findall(r'Name: GLIBC_([0-9.]+)',elf)]
if '/lib/ld-linux-armhf.so.3' not in elf or not versions or max(versions) > (2,31):
    raise SystemExit('Unexpected ARM loader or incompatible glibc requirement')
print('Highest required GLIBC version:', '.'.join(map(str,max(versions))))
PY
install -m644 assets/copyright "$stage/Lato-license.txt"
install -Dm644 examples/signal.png "$stage/assets/signal.png"
python3 - "$stage" "$origin" "${2:-}" <<'PY'
from pathlib import Path
from urllib.parse import urlsplit
import json, sys
root, origin, device = Path(sys.argv[1]), sys.argv[2], sys.argv[3]
u = urlsplit(origin)
if origin=='--local':
    args=['--local']
elif not u.hostname or u.username is not None or u.query or u.fragment:
    raise SystemExit('Invalid endpoint')
elif u.scheme=='wss' and device:
    args=['--display', origin, device]
elif origin=='https://'+u.netloc and not device:
    args=['--connect',origin]
else:
    raise SystemExit('Expected WSS endpoint and device ID or bare HTTPS origin')
manifest = dict(schema=1, id='ozma', name='Ozma Display', exec='bin/ozma',
                args=args, runAs='ui', homeKey='sigterm', env={'OZMA_WIDGET_ASSET_DIR':'assets'})
if origin=='--local':
    manifest.update(id='ozma-home', name='Ozma Home')
(root/'app.json').write_text(json.dumps(manifest, indent=2)+'\n')
PY
if [[ -n "${ALVIDAA_DIR:-}" ]]; then
    PYTHONPATH="$ALVIDAA_DIR/tools/homebrew" python3 -B - "$stage" <<'PY'
from native_app_pkg import validate_native_app_dir
from pathlib import Path
import sys
validate_native_app_dir(Path(sys.argv[1]))
print('Validated native package with alvidaa')
PY
fi
tar --sort=name --mtime=@0 --owner=0 --group=0 --numeric-owner -C "$stage" -czf "$archive" app.json bin assets Lato-license.txt
sha256sum "$archive"
