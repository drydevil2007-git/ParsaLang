#!/usr/bin/env python3
"""Build the M30 system-update fixtures in apps/updates/:

  parsaos-0.23.pupd          valid RSA-1024/SHA-256 signed update bundle
                             (version 0.23: updates /welcome.txt and
                             /etc/parsaos-release, adds
                             /usr/share/parsa/relnotes-0.23.txt, removes
                             /notes/todo.txt)
  parsaos-0.24-tampered.pupd same bundle with one payload byte flipped
                             (payload checksum mismatch)
  parsaos-0.24-badsig.pupd   same payload with a flipped signature byte
                             (signature verification failure)

Bundle layout (LF text header, blank line, binary payload):
  PARSAUPDATE1
  version=0.23
  release=ParsaOS 0.23 update
  sha256=<hex sha256 of the payload>
  signature=<hex 128-byte RSA signature over the canonical header>
  payload_len=<decimal>
  <blank line>
  <payload: records of u32le path_len, path, u32le data_len, data;
   data_len == 0xFFFFFFFF marks a deleted path>

The RSA keypair is the DEMO vendor key shared with the M27 dongle
fixtures (tools/build_licenses.py); the public modulus is embedded in
kernel/arch/aarch64/src/update.rs and the private exponent below only
signs test bundles. Pure Python, deterministic.
"""
import hashlib
import os
import struct

ROOT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..")
OUT = os.path.join(ROOT, "apps", "updates")

N = int("95f5aabaf241165074e74fc1dbbbf470f5c6ebdb104480d010736bf0886b7701e521b3b75a5e299c224db7b4e49fa167794733b977c0d941d8c875aa142466356ca1e52f3ddd9e5bd0019dc891dc2d8e83701ab094481bb09e669d7af4ef0aad3786ff9e4396481f4ef12467ba5187bae23773ab033559b17f273c04dbb98b1f", 16)
D = int("2cbd94079cb9808fd6a120b1a4fe69cabdf9706af66a89c809f075d6d8ccbf3fe87deaa19cab955c88fb8900c6693dfda238751d33b66cdb7173356fddfc92258eea8641962607c1068602c82bf46df5a6d975520670538abe5a80360e6aa9d492f106ec820087c332b51399e2f5355afa79bff83b72cfb5751ac15dd2504db1", 16)
DIGEST_INFO = bytes.fromhex("3031300d060960864801650304020105000420")
DELETE = 0xFFFFFFFF


def sign(msg: bytes) -> bytes:
    h = hashlib.sha256(msg).digest()
    di = DIGEST_INFO + h
    ps = b"\xff" * (128 - 3 - len(di))
    em = b"\x00\x01" + ps + b"\x00" + di
    return pow(int.from_bytes(em, "big"), D, N).to_bytes(128, "big")


def payload_bytes(records):
    out = bytearray()
    for path, data in records:
        p = path.encode("utf-8")
        out += struct.pack("<I", len(p)) + p
        if data is None:
            out += struct.pack("<I", DELETE)
        else:
            out += struct.pack("<I", len(data)) + data
    return bytes(out)


def canonical(version: str, release: str, sha_hex: str) -> bytes:
    return f"PARSAUPDATE1\nversion={version}\nrelease={release}\nsha256={sha_hex}\n".encode("utf-8")


def bundle(version: str, release: str, records, sig_mutator=None, payload_mutator=None) -> bytes:
    payload = payload_bytes(records)
    sha_hex = hashlib.sha256(payload).hexdigest()
    sig = bytearray(sign(canonical(version, release, sha_hex)))
    if sig_mutator:
        sig_mutator(sig)
    if payload_mutator:
        payload = payload_mutator(bytearray(payload))
    header = (
        f"PARSAUPDATE1\n"
        f"version={version}\n"
        f"release={release}\n"
        f"sha256={sha_hex}\n"
        f"signature={bytes(sig).hex()}\n"
        f"payload_len={len(payload)}\n"
        f"\n"
    ).encode("utf-8")
    return header + payload


def main():
    os.makedirs(OUT, exist_ok=True)
    records = [
        ("/welcome.txt",
         "Welcome to ParsaOS 0.23!\n"
         "سلام، به پارسا خوش آمدید — نسخهٔ ۰٫۲۳\n"
         "This system was updated by a signed ParsaOS update bundle.\n".encode("utf-8")),
        ("/etc/parsaos-release", b"name=ParsaOS\nversion=0.23\n"),
        ("/usr/share/parsa/relnotes-0.23.txt",
         "ParsaOS 0.23 release notes\n"
         "- App Store: catalog, install/remove, GUI window\n"
         "- System update: signed bundles, checksum, rollback\n"
         "- Verified by the RSA-1024/SHA-256 demo update key\n".encode("utf-8")),
        ("/notes/todo.txt", None),
    ]
    good = bundle("0.23", "ParsaOS 0.23 update", records)
    records24 = [
        ("/welcome.txt",
         "Welcome to ParsaOS 0.24!\n"
         "سلام، به پارسا خوش آمدید — نسخهٔ ۰٫۲۴\n"
         "This second signed update stacks on 0.23 for multi-step rollback.\n".encode("utf-8")),
        ("/etc/parsaos-release", b"name=ParsaOS\nversion=0.24\n"),
        ("/usr/share/parsa/relnotes-0.24.txt",
         "ParsaOS 0.24 release notes\n"
         "- Stacked signed updates with multi-step rollback\n"
         "- Remote App Store catalog sync + HTTP package downloads\n".encode("utf-8")),
    ]
    good24 = bundle("0.24", "ParsaOS 0.24 update", records24)

    def flip_sig(sig):
        sig[10] ^= 0x01

    def flip_payload(payload):
        payload[-1] ^= 0x01
        return bytes(payload)

    badsig = bundle("0.24", "ParsaOS 0.24 bad-signature fixture", records, sig_mutator=flip_sig)
    tampered = bundle("0.24", "ParsaOS 0.24 tampered fixture", records, payload_mutator=flip_payload)
    for name, data in (
        ("parsaos-0.23.pupd", good),
        ("parsaos-0.24.pupd", good24),
        ("parsaos-0.24-tampered.pupd", tampered),
        ("parsaos-0.24-badsig.pupd", badsig),
    ):
        path = os.path.join(OUT, name)
        with open(path, "wb") as f:
            f.write(data)
        print(f"{path}: {len(data)} bytes")


if __name__ == "__main__":
    main()
