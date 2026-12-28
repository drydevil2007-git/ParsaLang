#!/usr/bin/env python3
"""Build apps/hello-windows/hello.exe: a crafted PE32+ x86-64 console
program (milestone 22) importing kernel32!WriteConsoleA + ExitProcess.
Hand-assembled .text; no Windows toolchain needed. The ParsaOS x86_64
PE loader maps sections, patches the IAT to kernel Win32 stubs, and
calls the entry point.
"""
import os
import struct

ROOT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..")
OUT = os.path.join(ROOT, "apps", "hello-windows", "hello.exe")
MSG = b"Hello from a Windows EXE on ParsaOS!\r\n"
TEXT_RVA, RDATA_RVA = 0x1000, 0x2000
# .rdata layout: import dir (40) | ILT (24) | IAT (24) | dll name |
# hint/name WriteConsoleA | hint/name ExitProcess
ILT_RVA = RDATA_RVA + 40
IAT_RVA = ILT_RVA + 24
DLLNAME_RVA = IAT_RVA + 24
HINT1_RVA = DLLNAME_RVA + 16
HINT2_RVA = HINT1_RVA + 18


def build_text():
    code = bytearray()
    code += bytes.fromhex("4883ec28")          # sub rsp, 0x28
    code += bytes.fromhex("31c9")              # xor ecx, ecx (handle ignored by stub)
    lea_at = len(code)
    code += bytes.fromhex("488d15") + b"\0\0\0\0"   # lea rdx, [rip+msg]
    code += bytes.fromhex("41b8") + struct.pack("<I", len(MSG))  # mov r8d, len
    code += bytes.fromhex("4c8d4c2430")        # lea r9, [rsp+0x30]
    code += bytes.fromhex("48c7442420") + b"\0\0\0\0"  # mov [rsp+0x20], 0
    call1_at = len(code)
    code += bytes.fromhex("ff15") + b"\0\0\0\0"      # call [rip+IAT WriteConsoleA]
    code += bytes.fromhex("b92a000000")        # mov ecx, 42
    call2_at = len(code)
    code += bytes.fromhex("ff15") + b"\0\0\0\0"      # call [rip+IAT ExitProcess]
    code += bytes.fromhex("4883c428c3")        # add rsp,0x28; ret (unreached)
    msg_at = len(code)
    code += MSG
    def patch(at, instr_len, target_rva):
        disp = target_rva - (TEXT_RVA + at + instr_len)
        code[at + instr_len - 4:at + instr_len] = struct.pack("<i", disp)
    patch(lea_at, 7, TEXT_RVA + msg_at)
    patch(call1_at, 6, IAT_RVA)
    patch(call2_at, 6, IAT_RVA + 8)
    return bytes(code)


def build_rdata():
    r = bytearray(0x200)
    # Import descriptor: OriginalFirstThunk, Time, Fwd, Name, FirstThunk
    struct.pack_into("<IIIII", r, 0, ILT_RVA, 0, 0, DLLNAME_RVA, IAT_RVA)
    # ILT + IAT (identical until loader patches IAT)
    for base in (40, 64):
        struct.pack_into("<QQQ", r, base, HINT1_RVA, HINT2_RVA, 0)
    r[88:88 + 13] = b"kernel32.dll\0"
    struct.pack_into("<H", r, HINT1_RVA - RDATA_RVA, 0)
    r[HINT1_RVA - RDATA_RVA + 2:HINT1_RVA - RDATA_RVA + 2 + 14] = b"WriteConsoleA\0"
    struct.pack_into("<H", r, HINT2_RVA - RDATA_RVA, 0)
    r[HINT2_RVA - RDATA_RVA + 2:HINT2_RVA - RDATA_RVA + 2 + 12] = b"ExitProcess\0"
    return bytes(r)


def main():
    text = build_text()
    rdata = build_rdata()
    dos = bytearray(0x80)
    dos[0:2] = b"MZ"
    struct.pack_into("<I", dos, 0x3c, 0x80)  # e_lfanew
    coff = struct.pack("<HHIIIHH", 0x8664, 2, 0, 0, 0, 240, 0x0022)
    opt = bytearray(240)
    struct.pack_into("<HBB", opt, 0, 0x20B, 0, 0)          # PE32+
    struct.pack_into("<III", opt, 4, len(text), len(rdata), 0)
    struct.pack_into("<I", opt, 16, TEXT_RVA)              # entry
    struct.pack_into("<I", opt, 20, TEXT_RVA)              # base of code
    struct.pack_into("<Q", opt, 24, 0x140000000)           # ImageBase
    struct.pack_into("<II", opt, 32, 0x1000, 0x200)        # section/file align
    struct.pack_into("<HHHHHH", opt, 40, 6, 0, 0, 0, 6, 0)
    struct.pack_into("<I", opt, 56, 0x3000)                # SizeOfImage
    struct.pack_into("<I", opt, 60, 0x200)                 # SizeOfHeaders
    struct.pack_into("<H", opt, 68, 3)                     # console subsystem
    struct.pack_into("<I", opt, 108, 16)                   # NumberOfRvaAndSizes
    struct.pack_into("<II", opt, 112 + 8, RDATA_RVA, 40)   # import directory
    def section(name, vsize, vaddr, raw_size, raw_ptr, chars):
        s = bytearray(40)
        s[0:len(name)] = name
        struct.pack_into("<IIIIIIHHI", s, 8, vsize, vaddr, raw_size,
                         raw_ptr, 0, 0, 0, 0, chars)
        return bytes(s)
    headers = bytes(dos) + b"PE\0\0" + coff + bytes(opt)
    headers += section(b".text", len(text), TEXT_RVA, 0x200, 0x200, 0x60000020)
    headers += section(b".rdata", len(rdata), RDATA_RVA, 0x200, 0x400, 0x40000040)
    headers = headers.ljust(0x200, b"\0")
    exe = headers + text.ljust(0x200, b"\0") + rdata
    os.makedirs(os.path.dirname(OUT), exist_ok=True)
    with open(OUT, "wb") as f:
        f.write(exe)
    print(f"{OUT}: {len(exe)} bytes")


if __name__ == "__main__":
    main()
