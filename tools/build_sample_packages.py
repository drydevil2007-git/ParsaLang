#!/usr/bin/env python3
"""Build the milestone-19 sample packages seeded into ramfs:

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

Deterministic: fixed mtime/uid/gid/uname/gname, gzip mtime=0, so
re-running produces byte-identical packages (checked-in binaries,
like hello.elf). Python stdlib only.
"""
import gzip
import io
import os
import tarfile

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


def build_deb():
    with open(os.path.join(ROOT, "apps", "hello-linux", "hello.elf"), "rb") as f:
        hello_elf = f.read()
    control = (
        "Package: hello-parsa\n"
        "Version: 1.0\n"
        "Architecture: arm64\n"
        "Maintainer: ParsaOS <parsaos@example.invalid>\n"
        "Depends: libc6 (>= 2.36)\n"
        "Description: ParsaOS sample package (M19)\n"
        " A static aarch64 Linux ELF plus a readme, packaged as a\n"
        " real .deb to prove install + run end to end.\n"
    ).encode()
    readme = (
        "hello-parsa 1.0 - installed from a .deb on ParsaOS (M19).\n"
        "سلام! این فایل از داخل یک بسته‌ی دبیان نصب شده است.\n"
        "Run it: run /apps/hello-parsa/usr/bin/hello\n"
    ).encode()
    control_tar = tar_gz([("./control", control, 0o644, tarfile.REGTYPE, "")])
    data_tar = tar_gz([
        ("./usr/bin/hello", hello_elf, 0o755, tarfile.REGTYPE, ""),
        ("./usr/share/doc/hello-parsa/readme.txt", readme, 0o644,
         tarfile.REGTYPE, ""),
    ])
    deb = (b"!<arch>\n"
           + ar_member("debian-binary", b"2.0\n")
           + ar_member("control.tar.gz", control_tar)
           + ar_member("data.tar.gz", data_tar))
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
    for name, data in [("hello-parsa.deb", build_deb()),
                       ("hello-tar.tar.gz", build_tarball())]:
        path = os.path.join(OUT, name)
        with open(path, "wb") as f:
            f.write(data)
        print(f"{path}: {len(data)} bytes")


if __name__ == "__main__":
    main()
