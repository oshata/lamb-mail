#!/usr/bin/env bash
# ADR-0008 M8 — run the unprivileged-namespace probe in a throwaway VM.
#
#   bash packaging/vm/run.sh <name> <cloud-image-url>
#
# Containers share the host kernel, so the question "is an UNPRIVILEGED user
# permitted to create the namespaces the WebKit sandbox needs" cannot be asked in
# one. This boots a stock cloud image, runs packaging/vm/m8.sh at first boot via
# a hand-rolled NoCloud seed, prints the result, and powers off.
#
# ⚠ No libvirt. `virt-install` and `cloud-localds` are missing on this host and
# Bazzite is immutable, so layering them costs a reboot. genisoimage plus a
# direct qemu line needs neither.
#
# ⚠ No host port is bound and no SSH is used: the experiment is delivered by the
# seed and read back off the serial console. That keeps it a single reproducible
# artefact rather than a session of interactive driving, and avoids claiming a
# port from ~/Dev/DevEnv/registry/ports.tsv for a VM that lives for 90 seconds.
#
# Images land in dist/vm/ (gitignored). Evidence goes in docs/spike/.
set -uo pipefail

NAME="${1:?usage: run.sh <name> <cloud-image-url>}"
URL="${2:?usage: run.sh <name> <cloud-image-url>}"
HERE="$(cd "$(dirname "$0")" && pwd)"
VM="$HERE/../../dist/vm"
SEED="$VM/seed-$NAME"
mkdir -p "$VM" "$SEED"

IMG="$VM/$NAME.img"
if [ ! -s "$IMG" ]; then
  echo "==> fetching $NAME"
  curl -sSLo "$IMG" "$URL" || { echo "FAIL: download"; exit 1; }
fi
echo "==> $NAME image $(du -h "$IMG" | cut -f1)"

# The probe runs as a user this file creates, not as the image's default — those
# differ per distro (ubuntu / debian / fedora) and hardcoding one silently skips
# the unprivileged rungs on the others, which are the entire point.
{ echo '#cloud-config'
  echo '# ADR-0008 M8. The experiment is /root/m8.sh; this file only delivers it.'
  echo '# ⚠ write_files, never inline runcmd strings: the first version put shell'
  echo '#   into runcmd, entries containing ": " parsed as YAML mappings, and'
  echo '#   cloud-init failed schema validation and SKIPPED the module — while'
  echo '#   packages: still installed, so the boot looked entirely healthy.'
  echo 'users:'
  echo '  - default'
  echo '  - name: probe'
  echo '    lock_passwd: false'
  echo 'package_update: true'
  echo 'packages: [bubblewrap]'
  echo 'write_files:'
  echo '  - path: /root/m8.sh'
  echo "    permissions: '0755'"
  echo '    content: |'
  sed 's/^/      /' "$HERE/m8.sh"
  echo 'runcmd:'
  echo '  - [ bash, /root/m8.sh ]'
  echo '  - [ poweroff ]'
} > "$SEED/user-data"
printf 'instance-id: lm8-%s\nlocal-hostname: lm8\n' "$NAME" > "$SEED/meta-data"

python3 - "$SEED/user-data" <<'PY' || { echo "FAIL: user-data is not valid cloud-config"; exit 1; }
import sys, yaml
d = yaml.safe_load(open(sys.argv[1]))
assert d['runcmd'] == [['bash', '/root/m8.sh'], ['poweroff']], d.get('runcmd')
c = d['write_files'][0]['content']
assert c.startswith('#!/bin/bash') and 'LM8-END' in c
print(f"    cloud-config validates, script {len(c)} bytes")
PY

# ⚠ The two files must be named EXACTLY `user-data` and `meta-data` ON THE ISO.
# Naming them per-distro on disk and passing them to genisoimage put those names
# on the image, NoCloud rejected it with "device /dev/vdb with label=cidata not a
# valid seed", cloud-init fell back to DataSourceNone — and every module still
# ran, so the boot reached a login prompt looking perfectly healthy. Hence a
# staging directory per distro, and hence the no-output guard below.
genisoimage -quiet -output "$VM/seed-$NAME.iso" -volid cidata -joliet -rock \
  "$SEED/user-data" "$SEED/meta-data" || exit 1
rm -f "$VM/disk-$NAME.qcow2"
qemu-img create -q -f qcow2 -F qcow2 -b "$IMG" "$VM/disk-$NAME.qcow2" 20G || exit 1

echo "==> booting $NAME"
timeout 900 qemu-system-x86_64 \
  -enable-kvm -m 2048 -smp 2 \
  -drive "file=$VM/disk-$NAME.qcow2,if=virtio,format=qcow2" \
  -drive "file=$VM/seed-$NAME.iso,if=virtio,format=raw,readonly=on" \
  -nic user,model=virtio-net-pci \
  -nographic -serial mon:stdio -display none \
  > "$VM/console-$NAME.log" 2>&1

if ! grep -q LM8-END "$VM/console-$NAME.log"; then
  echo "FAIL: $NAME produced no probe output — the boot or cloud-init failed."
  echo "      A missing result is NOT a negative result; check the console log."
  grep -iE 'schema validation|module .* failed|Failed to start' "$VM/console-$NAME.log" | head -5
  exit 1
fi
sed -n '/LM8-BEGIN/,/LM8-END/p' "$VM/console-$NAME.log" \
  | sed 's/^\[ *[0-9.]*\] //; s/^cloud-init\[[0-9]*\]: //'
