#!/usr/bin/env python3
"""Build the sample packages seeded into ramfs (milestones 19+23):

  apps/packages/hello-parsa.deb   a real .deb (ar archive):
      debian-binary "2.0", control.tar.gz (Package/Version/
      Architecture/Depends metadata), data.tar.gz containing
      ./usr/bin/hello (a copy of apps/hello-linux/hello.elf, the
      M18 static aarch64 Linux ELF, mode 755) and
      ./usr/share/doc/hello-parsa/readme.txt.
      In the shell: `install /hello-parsa.deb`, then
      `run /apps/hello-parsa/usr/bin/hello`.

  apps/packages/hello-tar.tar.gz  a tarball with
      hello-tar/readme.txt + hello-tar/run.sh, plus two hostile
      entries the installer must refuse: `../evil.txt` (path
      traversal) and a symlink `hello-tar/link -> /etc/passwd`.
      In the shell: `pkg list /hello-tar.tar.gz`,
      `install /hello-tar.tar.gz`, `cat /apps/hello-tar/hello-tar/readme.txt`.

  apps/packages/hello-parsa-xz.deb  milestone 23: the same kind of
      .deb as hello-parsa.deb but with control.tar.xz + data.tar.xz
      (python lzma FORMAT_XZ, preset 6, CRC64 check — the real
      distro .deb combination), Package: hello-parsa-xz, payload
      ./usr/bin/hello (the M18 ELF) + readme. In the shell:
      `install /hello-parsa-xz.deb`, then
      `run /apps/hello-parsa-xz/usr/bin/hello`.

  apps/packages/hello-parsa-zst.deb  zstd-compressed equivalent to the root .deb.
  apps/packages/parsa-runtime_1.0_all.deb  local dependency fixture.
  Build apps/hello-linux/hello.elf first with tools/build_hello_elf.sh.

  apps/packages/hello-tar.tar.xz  milestone 23: XZ-compressed
      tarball (preset 6, CRC64) with hello-tar/readme-xz.txt +
      hello-tar/run-xz.sh. In the shell:
      `install /hello-tar.tar.xz`,
      `cat /apps/hello-tar/hello-tar/readme-xz.txt`.

Deterministic: fixed mtime/uid/gid/uname/gname, gzip mtime=0, xz
preset 6, so re-running produces byte-identical packages
(checked-in binaries, like hello.elf). Python stdlib only.
"""
import gzip
import io
import lzma
import os
import subprocess
import tarfile

try:
    from compression import zstd as zstd_codec
except ImportError:
    zstd_codec = None

ROOT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..")
OUT = os.path.join(ROOT, "apps", "packages")


def tar_bytes(entries):
    """entries: (name, data|None, mode, type, linkname) -> tar bytes."""
    raw = io.BytesIO()
    with tarfile.open(fileobj=raw, mode="w", format=tarfile.USTAR_FORMAT) as tf:
        for name, data, mode, typ, linkname in entries:
            info = tarfile.TarInfo(name)
            info.mtime = 0
            info.uid = info.gid = 0
            info.uname = info.gname = "root"
            info.mode = mode
            info.type = typ
            info.linkname = linkname or ""
            info.size = len(data) if data else 0
            tf.addfile(info, io.BytesIO(data) if data else None)
    return raw.getvalue()


def tar_gz(entries):
    buf = io.BytesIO()
    with gzip.GzipFile(filename="", mode="wb", fileobj=buf,
                       mtime=0, compresslevel=9) as gz:
        gz.write(tar_bytes(entries))
    return buf.getvalue()


def tar_xz(entries):
    """XZ stream, preset 6 + CRC64 check (distro .deb defaults)."""
    return lzma.compress(tar_bytes(entries), format=lzma.FORMAT_XZ,
                         preset=6, check=lzma.CHECK_CRC64)



def tar_zst(entries):
    """Emit a valid single-segment Zstandard frame with one raw block.

    Keeping the fixture raw makes this builder use only Python's stdlib;
    the kernel still uses zstd-codec for ordinary compressed frames.
    """
    payload = tar_bytes(entries)
    if zstd_codec is not None:
        return zstd_codec.compress(payload, level=10)
    try:
        return subprocess.run(["zstd", "-q", "-10", "-c"], input=payload,
                              check=True, capture_output=True).stdout
    except FileNotFoundError:
        pass
    size = len(payload)
    if size <= 255:
        descriptor, fcs = 0x20, bytes([size])
    elif size <= 65791:
        descriptor, fcs = 0x60, (size - 256).to_bytes(2, "little")
    elif size <= 0xffffffff:
        descriptor, fcs = 0xa0, size.to_bytes(4, "little")
    else:
        raise ValueError("sample tar too large for the fixture frame")
    if size > 128 * 1024:
        raise ValueError("sample tar too large for one raw zstd block")
    block_header = ((size << 3) | 1).to_bytes(3, "little")
    return b"\x28\xb5\x2f\xfd" + bytes([descriptor]) + fcs + block_header + payload


def ar_member(name, data):
    hdr = (
        f"{name + '/':<16}{'0':<12}{'0':<6}{'0':<6}"
        f"{'100644':<8}{len(data):<10}`\n"
    ).encode()
    assert len(hdr) == 60
    return hdr + data + (b"\n" if len(data) % 2 else b"")


def build_deb_variant(package, ext, compress, milestone):
    with open(os.path.join(ROOT, "apps", "hello-linux", "hello.elf"), "rb") as f:
        hello_elf = f.read()
    control = (
        f"Package: {package}\n"
        "Version: 1.0\n"
        "Architecture: arm64\n"
        "Maintainer: ParsaOS <parsaos@example.invalid>\n"
        "Depends: parsa-runtime (>= 1.0)\n"
        f"Description: ParsaOS sample package ({milestone})\n"
        " A static aarch64 Linux ELF plus a readme, packaged as a\n"
        " real .deb to prove install + run end to end.\n"
    ).encode()
    readme = (
        f"{package} 1.0 - installed from a .deb on ParsaOS ({milestone}).\n"
        "سلام! این فایل از داخل یک بسته‌ی دبیان نصب شده است.\n"
        f"Run it: run /apps/{package}/usr/bin/hello\n"
    ).encode()
    control_tar = compress([("./control", control, 0o644, tarfile.REGTYPE, "")])
    data_tar = compress([
        ("./usr/bin/hello", hello_elf, 0o755, tarfile.REGTYPE, ""),
        (f"./usr/share/doc/{package}/readme.txt", readme, 0o644,
         tarfile.REGTYPE, ""),
    ])
    deb = (b"!<arch>\n"
           + ar_member("debian-binary", b"2.0\n")
           + ar_member(f"control.tar.{ext}", control_tar)
           + ar_member(f"data.tar.{ext}", data_tar))
    return deb


def build_deb():
    return build_deb_variant("hello-parsa", "gz", tar_gz, "M19")


def build_deb_xz():
    return build_deb_variant("hello-parsa-xz", "xz", tar_xz, "M23")

def build_deb_zst():
    return build_deb_variant("hello-parsa-zst", "zst", tar_zst, "M24")

def build_deb_remote():
    return build_deb_variant("hello-remote", "gz", tar_gz, "M30 remote catalog download")


def build_runtime_deb():
    control = ("Package: parsa-runtime\nVersion: 1.0\nArchitecture: all\n"
               "Maintainer: ParsaOS <parsaos@example.invalid>\n"
               "Description: Local dependency resolver test runtime\n").encode()
    payload = b"parsa-runtime 1.0 installed from the local package cache.\n"
    return (b"!<arch>\n" + ar_member("debian-binary", b"2.0\n")
            + ar_member("control.tar.xz", tar_xz([("./control", control, 0o644, tarfile.REGTYPE, "")]))
            + ar_member("data.tar.xz", tar_xz([("./usr/share/parsa-runtime/runtime.txt", payload, 0o644, tarfile.REGTYPE, "")])) )


def build_tarball():
    readme = (
        "hello-tar: unpacked from hello-tar.tar.gz on ParsaOS (M19).\n"
        "The ../evil.txt traversal entry and the symlink in this\n"
        "archive must have been refused by the installer.\n"
    ).encode()
    script = b"#!/bin/sh\necho hello from a tarball script\n"
    return tar_gz([
        ("hello-tar/readme.txt", readme, 0o644, tarfile.REGTYPE, ""),
        ("hello-tar/run.sh", script, 0o755, tarfile.REGTYPE, ""),
        ("../evil.txt", b"path traversal payload\n", 0o644,
         tarfile.REGTYPE, ""),
        ("hello-tar/link", None, 0o777, tarfile.SYMTYPE, "/etc/passwd"),
    ])


def build_tarball_zstd():
    readme = (
        "hello-tar-zst: unpacked from hello-tar.tar.zst on ParsaOS (M24).\n"
        "This archive is a zstd frame and must install under /apps.\n"
    ).encode()
    return tar_zst([
        ("hello-tar/readme-zst.txt", readme, 0o644, tarfile.REGTYPE, ""),
    ])


def build_tarball_xz():
    readme = (
        "hello-tar-xz: unpacked from hello-tar.tar.xz on ParsaOS (M23).\n"
        "XZ/LZMA2 decompression happens in-kernel (xz.rs).\n"
    ).encode()
    script = b"#!/bin/sh\necho hello from an xz tarball script\n"
    return tar_xz([
        ("hello-tar/readme-xz.txt", readme, 0o644, tarfile.REGTYPE, ""),
        ("hello-tar/run-xz.sh", script, 0o755, tarfile.REGTYPE, ""),
    ])


def main():
    os.makedirs(OUT, exist_ok=True)
    for name, data in [("hello-parsa.deb", build_deb()),
                       ("hello-parsa-xz.deb", build_deb_xz()),
                       ("hello-parsa-zst.deb", build_deb_zst()),
                       ("hello-tar.tar.gz", build_tarball()),
                       ("hello-tar.tar.xz", build_tarball_xz()),
                       ("hello-tar.tar.zst", build_tarball_zstd()),
                       ("parsa-runtime_1.0_all.deb", build_runtime_deb()),
                       ("hello-remote.deb", build_deb_remote())]:
        path = os.path.join(OUT, name)
        with open(path, "wb") as f:
            f.write(data)
        print(f"{path}: {len(data)} bytes")


if __name__ == "__main__":
    main()
