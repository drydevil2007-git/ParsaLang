#!/usr/bin/env python3
"""Build the M27 dongle/license fixtures in apps/licenses/:

  parsa-dongle.lic       valid RSA-1024 signed license (demo vendor key)
  parsa-dongle-bad.lic   same payload with one signature byte flipped

The RSA keypair is a DEMO vendor key for the ParsaOS test suite; the
public modulus is embedded in kernel/arch/aarch64/src/dongle.rs and
the private exponent below only signs test licenses. Signing uses
raw RSA + PKCS#1 v1.5 SHA-256 padding (pure Python, no dependencies).
"""
import hashlib
import os

ROOT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..")
OUT = os.path.join(ROOT, "apps", "licenses")

N = int("95f5aabaf241165074e74fc1dbbbf470f5c6ebdb104480d010736bf0886b7701e521b3b75a5e299c224db7b4e49fa167794733b977c0d941d8c875aa142466356ca1e52f3ddd9e5bd0019dc891dc2d8e83701ab094481bb09e669d7af4ef0aad3786ff9e4396481f4ef12467ba5187bae23773ab033559b17f273c04dbb98b1f", 16)
D = int("2cbd94079cb9808fd6a120b1a4fe69cabdf9706af66a89c809f075d6d8ccbf3fe87deaa19cab955c88fb8900c6693dfda238751d33b66cdb7173356fddfc92258eea8641962607c1068602c82bf46df5a6d975520670538abe5a80360e6aa9d492f106ec820087c332b51399e2f5355afa79bff83b72cfb5751ac15dd2504db1", 16)
DIGEST_INFO = bytes.fromhex("3031300d060960864801650304020105000420")


def sign(msg: bytes) -> bytes:
    h = hashlib.sha256(msg).digest()
    di = DIGEST_INFO + h
    ps = b"\xff" * (128 - 3 - len(di))
    em = b"\x00\x01" + ps + b"\x00" + di
    return pow(int.from_bytes(em, "big"), D, N).to_bytes(128, "big")


PAYLOAD = (
    "vendor=ParsaSoft\n"
    "licensee=شرکت نمونه حسابداری\n"
    "app=parsa-accounting\n"
    "seats=5\n"
    "expires=2027-12-31"
)


def main():
    os.makedirs(OUT, exist_ok=True)
    sig = sign(PAYLOAD.encode("utf-8"))
    good = f"PARSADONGLE1\n{PAYLOAD}\nsignature={sig.hex()}\n"
    bad_sig = bytearray(sig)
    bad_sig[10] ^= 1
    bad = f"PARSADONGLE1\n{PAYLOAD}\nsignature={bytes(bad_sig).hex()}\n"
    with open(os.path.join(OUT, "parsa-dongle.lic"), "w", encoding="utf-8", newline="\n") as f:
        f.write(good)
    with open(os.path.join(OUT, "parsa-dongle-bad.lic"), "w", encoding="utf-8", newline="\n") as f:
        f.write(bad)
    print(f"{OUT}/parsa-dongle.lic: {len(good)} bytes")
    print(f"{OUT}/parsa-dongle-bad.lic: {len(bad)} bytes")


if __name__ == "__main__":
    main()
