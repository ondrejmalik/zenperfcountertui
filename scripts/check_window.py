"""Verify the shipped PE32+ binary runs without a console on Windows x64."""

import struct
import sys
from pathlib import Path


def check_binary(path: Path, *, gui: bool) -> None:
    with path.open("rb") as binary:
        dos = binary.read(64)
        if len(dos) < 64 or dos[:2] != b"MZ":
            raise ValueError(f"{path} has no DOS header")
        binary.seek(struct.unpack_from("<I", dos, 60)[0])
        pe = binary.read(94)
    if len(pe) != 94 or pe[:4] != b"PE\0\0":
        raise ValueError(f"{path} has no PE header")
    machine = struct.unpack_from("<H", pe, 4)[0]
    magic = struct.unpack_from("<H", pe, 24)[0]
    subsystem = struct.unpack_from("<H", pe, 24 + 68)[0]
    if (machine, magic, subsystem) != (0x8664, 0x20B, 2 if gui else 3):
        raise ValueError(f"Invalid PE for {path.name}: {machine=:#x} {magic=:#x} {subsystem=}")


def check_window(path: Path) -> None:
    check_binary(path, gui=True)


if __name__ == "__main__":
    check_window(Path(sys.argv[1]))
