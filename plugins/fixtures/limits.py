"""Two test modules without a WAT compiler. The loops stay in the sandbox."""

import json
from pathlib import Path
import sys


def section(number, data):
    assert len(data) < 128
    return bytes([number, len(data)]) + data


def fixture(name, code):
    manifest = json.dumps(
        dict(name=name, source=name, version="1", prefixes=[name + ":"], domains=[]), separators=(",", ":")
    ).encode()
    assert 64 <= len(manifest) < 112
    # i32.const uses a signed length, hence two bytes above 63.
    describe = b"\x00\x41\x00\x41" + bytes([128 + len(manifest), 0]) + b"\x10\x00\x1a\x0b"
    load = b"\x00" + code + b"\x0b"
    return b"".join(
        [
            b"\0asm\x01\0\0\0",
            section(1, b"\x02\x60\x02\x7f\x7f\x01\x7f\x60\x00\x00"),
            section(2, b"\x01\x11lavalink:plugin/1\x04give\x00\x00"),
            section(3, b"\x02\x01\x01"),
            section(4, b"\x01\x70\x00\x01"),
            section(5, b"\x01\x00\x01"),
            section(7, b"\x04\x06memory\x02\x00\x08describe\x00\x01\x04load\x00\x02\x04open\x00\x02"),
            section(10, b"\x02" + bytes([len(describe)]) + describe + bytes([len(load)]) + load),
            section(11, b"\x01\x00\x41\x00\x0b" + bytes([len(manifest)]) + manifest),
        ]
    )


if __name__ == "__main__":
    target = Path(sys.argv[1])
    # The table grows in steps of 32 elements until rejection, then the module traps.
    table = bytes.fromhex("03 40 d0 70 41 20 fc 0f 00 41 7f 47 0d 00 0b 00")
    (target / "table.wasm").write_bytes(fixture("table", table))
    (target / "recursion.wasm").write_bytes(fixture("recursion", b"\x10\x02"))
