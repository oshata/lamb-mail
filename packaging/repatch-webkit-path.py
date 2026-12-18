#!/usr/bin/env python3
"""Re-point the bundled libwebkit2gtk's compiled-in helper path to an ABSOLUTE one.

The INVERSE of the patch `build-appimage.sh` applies. Used only by
`sandbox-relocate.sh`, to build ADR-0008's proposed layout out of a shipped
AppDir without rebuilding it.

    repatch-webkit-path.py <libwebkit2gtk-4.1.so.0> <cache-root>

The shipped library already carries the *relative* path, NUL-padded to the
length of the original absolute one (40 and 57 bytes — ADR-0008 M1). That
padding is the slot, so a longer absolute replacement can be written back into
the same offset. The slot is **measured here rather than assumed**: getting it
wrong truncates an exec path, and ADR-0008 is explicit that a silently
truncated exec path is a security bug and not a cosmetic one. A slot that is
too small is a hard failure, never a shortened write.
"""
import sys
from pathlib import Path

RELATIVE_LIBEXEC = "usr/libexec/webkit2gtk-4.1"
RELATIVE_BUNDLE = "usr/libexec/webkit2gtk-4.1/injected-bundle/"


def main() -> int:
    if len(sys.argv) != 3:
        print(__doc__, file=sys.stderr)
        return 2
    lib, cache = Path(sys.argv[1]), sys.argv[2]
    if not cache.startswith("/"):
        raise SystemExit(f"cache root must be absolute: {cache!r}")
    data = bytearray(lib.read_bytes())

    def repatch(old: str, new: str) -> int:
        ob, nb = old.encode(), new.encode()
        count, i = 0, 0
        while (j := data.find(ob, i)) >= 0:
            end = j + len(ob)
            while end < len(data) and data[end] == 0:  # the NUL padding IS the slot
                end += 1
            slot = end - j
            if len(nb) > slot:
                raise SystemExit(
                    f"slot too small: {new!r} is {len(nb)} bytes, slot is {slot}"
                )
            data[j : j + slot] = nb + b"\x00" * (slot - len(nb))
            i, count = end, count + 1
        return count

    # Longest first: the injected-bundle path contains the libexec path.
    n1 = repatch(RELATIVE_BUNDLE, f"{cache}/w/injected-bundle/")
    n2 = repatch(RELATIVE_LIBEXEC, f"{cache}/w")
    if n1 == 0 and n2 == 0:
        raise SystemExit(
            "no relative WebKit libexec path found — "
            "was this AppDir built by build-appimage.sh?"
        )
    lib.write_bytes(bytes(data))
    print(f"    re-patched {n1} injected-bundle + {n2} libexec reference(s) -> {cache}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
