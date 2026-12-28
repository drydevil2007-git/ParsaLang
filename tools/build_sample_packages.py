#!/usr/bin/env python3
"""Build the milestone-19 sample packages seeded into ramfs:

  apps/packages/hello-parsa.deb   a real .deb (ar archive):
      debian-binary "2.0", control.tar.gz (Package/Version/
      Architecture/Depends metadata), data.tar.gz containing
      ./usr/share/doc/hello-parsa/readme.txt and
      ./usr/share/parsa/hello.parsa.
      In the shell: `install /hello-parsa.deb`, then `cat` the
      installed readme or source file.

  apps/packages/hello-tar.tar.gz  a tarball with
      hello-tar/readme.txt + hello-tar/run.sh, plus two hostile
      entries the installer must refuse: `../evil.txt` (path
      traversal) and a symlink `hello-tar/link -> /etc/passwd`.
      In the shell: `pkg list /hello-tar.tar.gz`,
      `install /hello-tar.tar.gz`, `cat /apps/hello-tar/hello-tar/readme.txt`.

Deterministic: fixed mtime/uid/gid/uname/gname, gzip mtime=0, so
re-running produces byte-identical checked-in sample packages.
Python stdlib only.
"""
import gzip
import io
import lzma
import os
import tarfile
try:
    from compression import zstd as zstd_codec
except ImportError:
    zstd_codec = None

ROOT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..")
OUT = os.path.join(ROOT, "apps", "packages")


def tar_gz(entries):
    """entries: (name, data|None, mode, type, linkname) -> .tar.gz bytes."""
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
    buf = io.BytesIO()
    with gzip.GzipFile(filename="", mode="wb", fileobj=buf,
                       mtime=0, compresslevel=9) as gz:
        gz.write(raw.getvalue())
    return buf.getvalue()


def ar_member(name, data):
    hdr = (
        f"{name + '/':<16}{'0':<12}{'0':<6}{'0':<6}"
        f"{'100644':<8}{len(data):<10}`\n"
    ).encode()
    assert len(hdr) == 60
    return hdr + data + (b"\n" if len(data) % 2 else b"")


def compress_tar(entries, compression):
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
    payload = raw.getvalue()
    if compression == "gz":
        out = io.BytesIO()
        with gzip.GzipFile(filename="", mode="wb", fileobj=out,
                           mtime=0, compresslevel=9) as gz:
            gz.write(payload)
        return out.getvalue()
    if compression == "xz":
        return lzma.compress(payload, format=lzma.FORMAT_XZ, preset=6)
    if compression == "zst":
        if zstd_codec is not None:
            return zstd_codec.compress(payload, level=10)
        # A standards-compliant single-segment Zstandard frame with a raw
        # block keeps the sample builder usable on Python before 3.14 too.
        # The kernel decoder also accepts ordinary compressed zstd blocks.
        size = len(payload)
        if size <= 255:
            desc, fcs = 0x20, bytes([size])
        elif size <= 65791:
            desc, fcs = 0x60, (size - 256).to_bytes(2, "little")
        elif size <= 0xffffffff:
            desc, fcs = 0xa0, size.to_bytes(4, "little")
        else:
            desc, fcs = 0xe0, size.to_bytes(8, "little")
        if size > 128 * 1024:
            raise ValueError("sample tar is too large for one raw zstd block")
        block_header = ((size << 3) | 1).to_bytes(3, "little")
        return b"\x28\xb5\x2f\xfd" + bytes([desc]) + fcs + block_header + payload
    raise ValueError(compression)


def build_deb(compression="gz"):
    with open(os.path.join(ROOT, "lang", "examples", "hello.parsa"), "rb") as f:
        hello_source = f.read()
    control = (
        "Package: hello-parsa\n"
        "Version: 1.0\n"
        "Architecture: arm64\n"
        "Maintainer: ParsaOS <parsaos@example.invalid>\n"
        "Depends: libc6 (>= 2.36)\n"
        "Description: ParsaOS sample package (M19)\n"
        " A ParsaLang sample plus a readme, packaged as a real .deb\n"
        " to prove safe package installation end to end.\n"
    ).encode()
    readme = (
        "hello-parsa 1.0 - installed from a .deb on ParsaOS (M19).\n"
        "سلام! این فایل از داخل یک بسته‌ی دبیان نصب شده است.\n"
        "Source: /apps/hello-parsa/usr/share/parsa/hello.parsa\n"
    ).encode()
    control_tar = compress_tar([("./control", control, 0o644, tarfile.REGTYPE, "")], compression)
    data_tar = compress_tar([
        ("./usr/share/doc/hello-parsa/readme.txt", readme, 0o644,
         tarfile.REGTYPE, ""),
        ("./usr/share/parsa/hello.parsa", hello_source, 0o644,
         tarfile.REGTYPE, ""),
    ], compression)
    suffix = {"gz": "gz", "xz": "xz", "zst": "zst"}[compression]
    deb = (b"!<arch>\n"
           + ar_member("debian-binary", b"2.0\n")
           + ar_member(f"control.tar.{suffix}", control_tar)
           + ar_member(f"data.tar.{suffix}", data_tar))
    return deb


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


def main():
    os.makedirs(OUT, exist_ok=True)
    for name, data in [("hello-parsa.deb", build_deb("gz")),
                       ("hello-parsa-xz.deb", build_deb("xz")),
                       ("hello-parsa-zst.deb", build_deb("zst")),
                       ("hello-tar.tar.gz", build_tarball())]:
        path = os.path.join(OUT, name)
        with open(path, "wb") as f:
            f.write(data)
        print(f"{path}: {len(data)} bytes")


if __name__ == "__main__":
    main()
