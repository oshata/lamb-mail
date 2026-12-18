#!/bin/bash
# ADR-0008 M8 — is an UNPRIVILEGED user permitted to create the namespaces the
# WebKit sandbox needs, on a stock distribution?
#
# Every positive row in this project was produced with CAP_SYS_ADMIN: M6's 3/3
# relocation ran `docker --privileged`, and the one real-desktop observation was
# a single machine. Containers share the host kernel, so this cannot be asked in
# one. Hence a VM, and this script is the whole experiment.
#
# ⚠⚠ THIS IS THE SECOND VERSION, and the first one was wrong in the exact way
# ADR-0008 M7 warns about. It ran ONE invocation —
#     bwrap --dev-bind / / --unshare-user --unshare-net true
# — got exit 1 on Ubuntu 24.04, and would have been written up as "an
# unprivileged user is not permitted". But the error was
#     bwrap: loopback: Failed RTM_NEWADDR: Operation not permitted
# which is bwrap bringing up `lo` INSIDE a network namespace it had already
# created. It had got past CLONE_NEWUSER entirely. A single exit code cannot
# tell "the user namespace was refused" from "the user namespace was created and
# something later failed", and those have opposite consequences for this ADR.
#
# So the probe is a LADDER now: each rung adds one capability, and the rung that
# first fails is the answer. `unshare --user` without `--map-root-user` is the
# load-bearing one — it separates CREATING a user namespace from WRITING its
# uid_map, which is what Ubuntu's AppArmor restriction actually governs.
echo "=====LM8-BEGIN====="
. /etc/os-release
echo "distro: $PRETTY_NAME"
echo "kernel: $(uname -r)"
echo "bwrap:  $(bwrap --version 2>&1 || echo MISSING)"

echo "--- the sysctls everyone reads, which M7 proved are not the answer ---"
for s in kernel.apparmor_restrict_unprivileged_userns \
         kernel.unprivileged_userns_clone \
         user.max_user_namespaces; do
  echo "  $s = $(sysctl -n "$s" 2>/dev/null || echo '<unset>')"
done

step() { # <label> <command...>  — run as the unprivileged user, report rc + why
  local label="$1"; shift
  runuser -u probe -- "$@" >/tmp/o 2>&1
  local rc=$?
  printf '  %-42s -> %s%s\n' "$label" "$rc" \
    "$( [ $rc -ne 0 ] && echo "   [$(head -c 100 /tmp/o | tr '\n' ' ')]" )"
}

echo "--- rung 1: can an unprivileged user CREATE a user namespace at all? ---"
# The discriminator. If this succeeds, creation is permitted and anything failing
# below is a LATER step, not a policy refusal.
step "unshare --user (create only)" unshare --user true
step "unshare --user --map-root-user (write uid_map)" unshare --user --map-root-user true
step "unshare --user --map-user=1000 (map self)" unshare --user --map-user=1000 true

echo "--- rung 2: bwrap, one capability at a time ---"
# bwrap always creates a user namespace when unprivileged; these add to it.
step "bwrap (mount ns only)"            /usr/bin/bwrap --dev-bind / / true
step "bwrap --unshare-user"             /usr/bin/bwrap --dev-bind / / --unshare-user true
step "bwrap --unshare-user --unshare-pid" /usr/bin/bwrap --dev-bind / / --unshare-user --unshare-pid true
step "bwrap --unshare-user --unshare-ipc" /usr/bin/bwrap --dev-bind / / --unshare-user --unshare-ipc true
# ⚠ The rung the first version of this script ran, and mistook for the whole
# question. Kept, because WebKit's sandbox DOES unshare the network for the web
# process — but it is now visibly one rung among several rather than the verdict.
step "bwrap --unshare-user --unshare-net" /usr/bin/bwrap --dev-bind / / --unshare-user --unshare-net true
step "bwrap --unshare-all"               /usr/bin/bwrap --dev-bind / / --unshare-all true

echo "--- rung 3: does the namespace it made actually differ from ours? ---"
# A rung that "succeeds" without isolating anything would be the vacuous green
# this project keeps rediscovering. Compare the inode of the user namespace.
OURS=$(runuser -u probe -- readlink /proc/self/ns/user)
INNER=$(runuser -u probe -- /usr/bin/bwrap --dev-bind / / --unshare-user \
          readlink /proc/self/ns/user 2>/dev/null)
echo "  outside: ${OURS:-<none>}"
echo "  inside : ${INNER:-<failed>}"
if [ -n "$INNER" ] && [ "$INNER" != "$OURS" ]; then
  echo "  => a DIFFERENT user namespace was really created"
elif [ -n "$INNER" ]; then
  echo "  => SAME namespace: bwrap succeeded while isolating nothing"
else
  echo "  => could not enter one"
fi

# THE ROUTE-TO-YES ROW. An AppImage is an arbitrary UNPROFILED binary under
# $HOME. Ubuntu's restriction is AppArmor-profile-based, so the packaged path and
# a copy in $HOME can differ — and only the second describes what this project
# ships.
echo "--- rung 4: the same binary, unprofiled, under \$HOME (the AppImage case) ---"
cp /usr/bin/bwrap /home/probe/bwrap
chmod +x /home/probe/bwrap
chown probe:probe /home/probe/bwrap
step "\$HOME/bwrap --unshare-user"  /home/probe/bwrap --dev-bind / / --unshare-user true
step "\$HOME/bwrap --unshare-all"   /home/probe/bwrap --dev-bind / / --unshare-all true

# CONTROL. If root cannot do it either, the probe is broken and every row above
# measures the probe rather than the policy — M7's first invocation returned 1 on
# permitted and denied hosts alike and distinguished nothing, confidently.
echo "--- control: root must succeed, or the probe is measuring itself ---"
/usr/bin/bwrap --dev-bind / / --unshare-all true >/tmp/o 2>&1
printf '  %-42s -> %s   (must be 0)\n' "bwrap --unshare-all as root" "$?"

echo "--- apparmor ---"
aa-status 2>/dev/null | head -2 || echo "  aa-status unavailable"
ls /etc/apparmor.d/ 2>/dev/null | grep -iE 'bwrap|bubblewrap|unpriv|userns' \
  || echo "  no bwrap/bubblewrap/userns profile in /etc/apparmor.d"
echo "=====LM8-END====="
