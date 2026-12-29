#!/usr/bin/env python3
"""Build the M26 Windows-profile fixtures in apps/hello-windows/:

  parsa_ui.dll  - real PE32+ DLL with an export table, an import from
                  kernel32, and a DIR64 relocation (ImageBase 0x1B0000000;
                  the loader relocates it to 0x1A0000000)
  wingui.exe    - GUI-subsystem PE32+ app importing kernel32, user32
                  and parsa_ui.dll: calls the DLL export, creates a
                  window, paints text, pumps WM_CHAR messages, exits
                  on Enter
  isolation.exe - tries a kernel-pointer syscall (must be rejected)
                  and a direct ring-3 write to kernel memory (must
                  fault and be killed)

Machine code is assembled once with keystone and embedded below as
hex (no assembler needed at build time); the PE layout is written
by hand like tools/build_hello_exe.py. `hello.exe` (M22) stays in
build_hello_exe.py.
"""
import os
import struct

ROOT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..")
OUT = os.path.join(ROOT, "apps", "hello-windows")

TEXT_RVA, RDATA_RVA, DATA_RVA, RELOC_RVA = 0x1000, 0x2000, 0x3000, 0x4000

# --- assembled code (keystone, intel syntax) + RIP-relative patch sites ---
UI_BYTES = bytes.fromhex(
    "4883ec28488b150000000041b84d0000004c8d4c242048c744242000000000"
    "ff15000000004883c428b801000000c3b801000000c3")
UI_PATCHES = [(7, 11, "DATA_SLOT"), (33, 37, "IAT_WRITECONSOLE")]

ISO_BYTES = bytes.fromhex(
    "4883ec3848c744242000000000b901000000488d150000000041b8490000004c8d4c2428ff1500000000"
    "48c744242000000000b901000000ba0000004041b8100000004c8d4c2428ff150000000085c07556"
    "48c744242000000000b901000000488d150000000041b8540000004c8d4c2428ff1500000000"
    "b80000004031c948890848c744242000000000b901000000488d150000000041b8390000004c8d4c2428ff1500000000"
    "b963000000ff15000000004883c438c3")
ISO_PATCHES = [
    (21, 25, "MSG1"), (99, 103, "MSG2"), (147, 151, "MSG3"),
    (38, 42, "IAT_WRITECONSOLE"), (74, 78, "IAT_WRITECONSOLE"),
    (116, 120, "IAT_WRITECONSOLE"), (164, 168, "IAT_WRITECONSOLE"),
    (175, 179, "IAT_EXITPROCESS"),
]

WG_BYTES = bytes.fromhex(
    "4881ecc8000000b901000000ff1500000000c744242054010000c744242878000000c744243030020000"
    "c74424384001000048c74424400000000048c74424480000000048c74424500000000048c744245800000000"
    "31c9488d15000000004c8d050000000041b90000cf00ff15000000004989c44c89e1ba05000000ff1500000000"
    "4c89e1ff150000000048c744242026000000b90100000031d24531c04c8d0d00000000ff1500000000"
    "48c744242000000000b901000000488d150000000041b8260000004c8d4c2428ff1500000000"
    "488d4c246031d24531c04531c9ff150000000085c07e61817c24680201000075df488b44247083f80d7443"
    "448b2d00000000488d1500000000664289046a41ffc544892d0000000031c04489e84889442420b901000000"
    "31d241b8180000004c8d0d00000000ff1500000000eb9231c9ff1500000000eb8831c9ff15000000004881c4c8000000c3")
WG_PATCHES = [
    (14, 18, "IAT_PARSABANNER"), (91, 95, "CLS"), (98, 102, "TITLE"),
    (110, 114, "IAT_CREATEWINDOW"), (127, 131, "IAT_SHOWWINDOW"), (136, 140, "IAT_UPDATEWINDOW"),
    (162, 166, "READY_W"), (189, 193, "READY_A"), (168, 172, "IAT_TEXTOUT"), (314, 318, "IAT_TEXTOUT"),
    (206, 210, "IAT_WRITECONSOLE"), (225, 229, "IAT_GETMESSAGE"),
    (256, 260, "BUF_LEN"), (278, 282, "BUF_LEN"), (263, 267, "BUF"), (308, 312, "BUF"),
    (324, 328, "IAT_POSTQUIT"), (334, 338, "IAT_EXITPROCESS"),
]

BANNER = b"parsa_ui.dll: real PE DLL export running in ring 3 via Win32 syscall stubs!\r\n"
READY = b"Ready. Type something and press Enter."
MSG1 = b"isolation: testing syscall pointer validation + ring3 memory protection\r\n"
MSG2 = b"isolation: kernel pointer rejected by syscall; now trying a direct kernel write...\r\n"
MSG3 = b"isolation: UNEXPECTED: ring3 could write kernel memory!\r\n"


def align_up(v, a):
    return (v + a - 1) & ~(a - 1)


def build_pe(image_base, is_dll, subsystem, entry_rva, sections, dirs):
    """sections: [(name, rva, bytes, chars)]; dirs: {index: (rva, size)}."""
    ordered = sorted(sections, key=lambda s: s[1])
    headers_size = align_up(0x80 + 4 + 20 + 240 + 40 * len(sections), 0x200)
    raw_ptr = headers_size
    laid = []
    for name, rva, data, chars in ordered:
        raw_size = align_up(len(data), 0x200)
        laid.append((name, rva, data, chars, raw_ptr, raw_size))
        raw_ptr += raw_size
    sec_table = bytearray()
    for name, rva, data, chars, ptr, raw_size in laid:
        s = bytearray(40)
        s[0:len(name)] = name
        struct.pack_into("<IIIIIIHHI", s, 8, len(data), rva, raw_size, ptr, 0, 0, 0, 0, chars)
        sec_table += s
    size_of_image = align_up(max(rva + len(data) for _, rva, data, _ in sections), 0x1000)
    dos = bytearray(0x80)
    dos[0:2] = b"MZ"
    struct.pack_into("<I", dos, 0x3c, 0x80)
    coff = struct.pack("<HHIIIHH", 0x8664, len(sections), 0, 0, 0, 240,
                       0x0022 | (0x2000 if is_dll else 0))
    opt = bytearray(240)
    struct.pack_into("<HBB", opt, 0, 0x20B, 0, 0)
    code_size = sum(len(d) for _, rva, d, ch in sections if ch & 0x20000000)
    init_size = sum(len(d) for _, rva, d, ch in sections if ch & 0x40)
    struct.pack_into("<III", opt, 4, code_size, init_size, 0)
    struct.pack_into("<I", opt, 16, entry_rva)
    struct.pack_into("<I", opt, 20, TEXT_RVA)
    struct.pack_into("<Q", opt, 24, image_base)
    struct.pack_into("<II", opt, 32, 0x1000, 0x200)
    struct.pack_into("<HHHHHH", opt, 40, 6, 0, 0, 0, 6, 0)
    struct.pack_into("<I", opt, 56, size_of_image)
    struct.pack_into("<I", opt, 60, headers_size)
    struct.pack_into("<H", opt, 68, subsystem)
    struct.pack_into("<H", opt, 70, 0x0160)
    struct.pack_into("<QQQQII", opt, 72, 0x100000, 0x1000, 0x100000, 0x1000, 0, 16)
    for idx, (rva, size) in dirs.items():
        struct.pack_into("<II", opt, 112 + idx * 8, rva, size)
    headers = bytes(dos) + b"PE\0\0" + coff + bytes(opt) + bytes(sec_table)
    headers = headers.ljust(headers_size, b"\0")
    out = bytearray(headers)
    for name, rva, data, chars, ptr, raw_size in laid:
        assert len(out) == ptr, f"section {name} offset mismatch {len(out):#x} != {ptr:#x}"
        out += data.ljust(raw_size, b"\0")
    return bytes(out)


def lay_imports(rdata, base_rva, imports):
    """Append import descriptors + ILT/IAT + hint/names to rdata.
    imports: [(dll_name, [funcs])]. Returns (desc_rva, desc_size, slot_map)."""
    desc_rva = base_rva + len(rdata)
    n = len(imports)
    rdata += b"\0" * (20 * (n + 1))
    blocks = []
    for dll, funcs in imports:
        ilt_rva = base_rva + len(rdata)
        rdata += b"\0" * (8 * (len(funcs) + 1))
        iat_rva = base_rva + len(rdata)
        rdata += b"\0" * (8 * (len(funcs) + 1))
        blocks.append((dll, funcs, ilt_rva, iat_rva))
    slots = {}
    for dll, funcs, ilt_rva, iat_rva in blocks:
        for i, f in enumerate(funcs):
            hn_rva = base_rva + len(rdata)
            rdata += struct.pack("<H", 0) + f.encode() + b"\0"
            if len(rdata) % 2:
                rdata += b"\0"
            struct.pack_into("<Q", rdata, (ilt_rva - base_rva) + i * 8, hn_rva)
            struct.pack_into("<Q", rdata, (iat_rva - base_rva) + i * 8, hn_rva)
            slots[(dll.lower(), f)] = iat_rva + i * 8
    for idx, (dll, funcs, ilt_rva, iat_rva) in enumerate(blocks):
        name_rva = base_rva + len(rdata)
        rdata += dll.encode() + b"\0"
        struct.pack_into("<IIIII", rdata, (desc_rva - base_rva) + idx * 20,
                         ilt_rva, 0, 0, name_rva, iat_rva)
    return desc_rva, 20 * (n + 1), slots


def patch_text(code, patches, resolve):
    code = bytearray(code)
    for disp_off, end_off, name in patches:
        target = resolve(name)
        disp = target - (TEXT_RVA + end_off)
        struct.pack_into("<i", code, disp_off, disp)
    return bytes(code)


def build_ui_dll():
    image_base = 0x1B0000000
    rdata = bytearray(0x40)  # export directory placeholder
    funcs_rva = RDATA_RVA + len(rdata)
    rdata += struct.pack("<I", TEXT_RVA)
    names_rva = RDATA_RVA + len(rdata)
    rdata += b"\0\0\0\0"  # func name rva placeholder
    ords_rva = RDATA_RVA + len(rdata)
    rdata += struct.pack("<H", 0) + b"\0\0"
    dll_name_rva = RDATA_RVA + len(rdata)
    rdata += b"parsa_ui.dll\0"
    if len(rdata) % 4:
        rdata += b"\0" * (4 - len(rdata) % 4)
    func_name_rva = RDATA_RVA + len(rdata)
    rdata += b"parsa_banner\0"
    struct.pack_into("<I", rdata, names_rva - RDATA_RVA, func_name_rva)
    struct.pack_into("<IIIIIIIIII", rdata, 0, 0, 0, 0, dll_name_rva, 1, 1, 1,
                     funcs_rva, names_rva, ords_rva)
    desc_rva, desc_size, slots = lay_imports(rdata, RDATA_RVA, [("kernel32.dll", ["WriteConsoleA"])])
    banner_rva = RDATA_RVA + len(rdata)
    rdata += BANNER + b"\0"
    if len(rdata) % 4:
        rdata += b"\0" * (4 - len(rdata) % 4)
    data = struct.pack("<Q", image_base + banner_rva) + b"\0" * 8
    reloc = struct.pack("<IIHH", DATA_RVA, 12, (10 << 12) | 0, 0)
    targets = {"DATA_SLOT": DATA_RVA, "IAT_WRITECONSOLE": slots[("kernel32.dll", "WriteConsoleA")]}
    text = patch_text(UI_BYTES, UI_PATCHES, lambda n: targets[n])
    entry = TEXT_RVA + 47  # dllmain: mov eax,1; ret (at the end of UI_BYTES)
    dirs = {
        0: (RDATA_RVA, 0x40),
        1: (desc_rva, desc_size),
        5: (RELOC_RVA, len(reloc)),
        12: (slots[("kernel32.dll", "WriteConsoleA")] - 8, 16),
    }
    sections = [
        (b".text", TEXT_RVA, text, 0x60000020),
        (b".rdata", RDATA_RVA, bytes(rdata), 0x40000040),
        (b".data", DATA_RVA, data, 0xC0000040),
        (b".reloc", RELOC_RVA, reloc, 0x42000040),
    ]
    return build_pe(image_base, True, 3, entry, sections, dirs)


def build_isolation_exe():
    image_base = 0x140000000
    rdata = bytearray()
    desc_rva, desc_size, slots = lay_imports(
        rdata, RDATA_RVA, [("kernel32.dll", ["WriteConsoleA", "ExitProcess"])])
    msgs = {}
    for name, msg in (("MSG1", MSG1), ("MSG2", MSG2), ("MSG3", MSG3)):
        msgs[name] = RDATA_RVA + len(rdata)
        rdata += msg + b"\0"
    targets = dict(msgs)
    targets["IAT_WRITECONSOLE"] = slots[("kernel32.dll", "WriteConsoleA")]
    targets["IAT_EXITPROCESS"] = slots[("kernel32.dll", "ExitProcess")]
    text = patch_text(ISO_BYTES, ISO_PATCHES, lambda n: targets[n])
    dirs = {1: (desc_rva, desc_size), 12: (targets["IAT_WRITECONSOLE"], 16)}
    sections = [
        (b".text", TEXT_RVA, text, 0x60000020),
        (b".rdata", RDATA_RVA, bytes(rdata), 0x40000040),
    ]
    return build_pe(image_base, False, 3, TEXT_RVA, sections, dirs)


def build_wingui_exe():
    image_base = 0x140000000
    rdata = bytearray()
    imports = [
        ("kernel32.dll", ["WriteConsoleA", "ExitProcess", "GetTickCount"]),
        ("user32.dll", ["CreateWindowExW", "ShowWindow", "UpdateWindow", "GetMessageW",
                        "PostQuitMessage", "TextOutW", "DispatchMessageW", "DefWindowProcW"]),
        ("parsa_ui.dll", ["parsa_banner"]),
    ]
    desc_rva, desc_size, slots = lay_imports(rdata, RDATA_RVA, imports)
    strings = {}
    wide = [("CLS", "ParsaWnd"), ("TITLE", "ParsaOS Win32 Demo"), ("READY_W", READY.decode())]
    for name, s in wide:
        strings[name] = RDATA_RVA + len(rdata)
        rdata += s.encode("utf-16le") + b"\0\0"
    strings["READY_A"] = RDATA_RVA + len(rdata)
    rdata += READY + b"\0"
    data = bytearray(0x80)
    buf_rva, buf_len_rva = DATA_RVA, DATA_RVA + 64
    targets = dict(strings)
    targets["BUF"] = buf_rva
    targets["BUF_LEN"] = buf_len_rva
    targets["IAT_CREATEWINDOW"] = slots[("user32.dll", "CreateWindowExW")]
    targets["IAT_SHOWWINDOW"] = slots[("user32.dll", "ShowWindow")]
    targets["IAT_UPDATEWINDOW"] = slots[("user32.dll", "UpdateWindow")]
    targets["IAT_GETMESSAGE"] = slots[("user32.dll", "GetMessageW")]
    targets["IAT_POSTQUIT"] = slots[("user32.dll", "PostQuitMessage")]
    targets["IAT_TEXTOUT"] = slots[("user32.dll", "TextOutW")]
    targets["IAT_WRITECONSOLE"] = slots[("kernel32.dll", "WriteConsoleA")]
    targets["IAT_EXITPROCESS"] = slots[("kernel32.dll", "ExitProcess")]
    targets["IAT_PARSABANNER"] = slots[("parsa_ui.dll", "parsa_banner")]
    text = patch_text(WG_BYTES, WG_PATCHES, lambda n: targets[n])
    dirs = {1: (desc_rva, desc_size), 12: (slots[("kernel32.dll", "WriteConsoleA")], 24)}
    sections = [
        (b".text", TEXT_RVA, text, 0x60000020),
        (b".rdata", RDATA_RVA, bytes(rdata), 0x40000040),
        (b".data", DATA_RVA, bytes(data), 0xC0000040),
    ]
    return build_pe(image_base, False, 2, TEXT_RVA, sections, dirs)


def main():
    os.makedirs(OUT, exist_ok=True)
    outputs = {
        "parsa_ui.dll": build_ui_dll(),
        "isolation.exe": build_isolation_exe(),
        "wingui.exe": build_wingui_exe(),
    }
    for name, data in outputs.items():
        path = os.path.join(OUT, name)
        with open(path, "wb") as f:
            f.write(data)
        print(f"{path}: {len(data)} bytes")


if __name__ == "__main__":
    main()
