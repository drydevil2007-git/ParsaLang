# Compatibility Architecture — "Every Format Runs Here"

> **خلاصه فارسی:** ایده‌ی پارسا‌اواس این است که نرم‌افزار نباید زندانی یک سیستم‌عامل باشد.
> فایل اجرایی ویندوزی (`.exe`)، بسته‌ی لینوکسی (`.deb`) یا آرشیو (`.tar.gz`) را روی
> پارسا‌اواس باز می‌کنی، سیستم خودش تشخیص می‌دهد این فایل مال چه دنیایی است، و با یک
> دکمه «پروفایل سازگاری» مناسب را روشن می‌کند: بومی پارسا، لینوکس، ویندوز، یا ویندوز ۷
> قدیمی (برای نرم‌افزارهای حسابداری و برنامه‌های قدیمی که فقط روی ویندوز ۷ کار می‌کنند).
> هر برنامه در جعبه‌ی خودش (sandbox) اجرا می‌شود تا خراب‌کاری‌اش به بقیه‌ی سیستم نرسد.
> این سند صادقانه می‌گوید هر لایه چقدر کار دارد، کجاها واقعاً شدنی است و کجاها
> (مثل درایورهای کرنلی و بعضی قفل‌های سخت‌افزاری) احتمالاً هیچ‌وقت کامل نمی‌شود.

## The vision

Software is trapped. A program written for Windows does not run on Linux; a
Linux package does not run on Windows; an old accounting package only runs on
Windows 7, so an office keeps an ancient, unpatched machine alive just for
one program. The user did nothing wrong — the file is right there — but the
operating system refuses it because it speaks the wrong dialect.

ParsaOS's answer: **the environment is switchable, per app, with one
button.** You open a file; ParsaOS detects what world it belongs to and
suggests a *compatibility profile*; you confirm (or override) with one click;
the app runs inside that profile, in its own sandbox. Native ParsaLang apps
remain first-class — compatibility is a bridge, not the destination.

This document is the design for that bridge, written honestly: what the
problem actually consists of, what each profile requires, in what order we
build it, and where the hard limits are.

## The problem has layers (a file extension is the least of it)

"Run an `.exe`" sounds like one problem. It is at least five, stacked:

1. **File format.** How the bytes are packaged: PE (`.exe`/`.dll`), ELF
   (Linux binaries), `ar` archive (`.deb`), gzip/tar (`.tar.gz`), our own
   `PBC1` bytecode, `.parsa` source. Parsing these is the easy part —
   formats are documented and stable.
2. **ABI / OS APIs.** What the running program *asks the OS to do*. A Linux
   ELF makes Linux syscalls (`read`, `mmap`, `futex`, …). A Windows program
   calls Win32 APIs (`CreateFileW`, `MessageBoxW`, GDI drawing, the
   registry, COM). The loader can read the file perfectly and the program
   will still die on its first API call if nobody answers in its language.
   This layer is where 90% of the work lives.
3. **CPU architecture.** An x86_64 binary contains x86_64 instructions. On
   an ARM64 machine (our current primary target) those instructions mean
   nothing without translation/emulation, no matter how good the API layer
   is. Architecture and OS are independent axes: there are ARM64 Windows
   binaries and x86_64 Linux binaries.
4. **Dependencies and runtime versions.** Real programs are not one file.
   A `.deb` declares dependencies on specific library versions. A Windows
   accounting app may need a specific .NET Framework, a Visual C++
   redistributable, SQL Server or Access (Jet/ACE) database engine, Crystal
   Reports, and three DLLs the installer drops in `System32`. Version
   matters: the same API behaving slightly differently across Windows
   versions is exactly why some software "only works on Windows 7."
5. **Drivers, dongles, printing.** The layer nobody can fully fake:
   kernel-mode drivers, USB hardware locks (dongles) that accounting and
   CAD software check before starting, printer drivers with exact page
   layout, smart-card readers, serial-port devices. User-space translation
   cannot conjure a kernel driver.

### The accounting-software test case

Iranian accounting software is the motivating example, so it is worth naming
what it typically drags in:

- Win32 GUI (often Delphi or C#/WinForms era), 32-bit even on 64-bit Windows.
- .NET Framework and/or VC++ runtimes of a specific vintage; sometimes
  Borland BDE or other long-dead middleware.
- A database: SQL Server Express, Access `.mdb`, or a proprietary file
  format; sometimes a server component on another machine on the LAN.
- A USB hardware lock checked at startup and periodically.
- Printing: invoices and official forms on specific printers, exact layout,
  Persian fonts, codepage-1256 / Arabic-script text handling, Jalali dates.
- Persian text done the old way: visual-order hacks, custom fonts, or
  codepages instead of Unicode — which breaks in interesting ways on any
  modern system, let alone a translated one.

Any compatibility design that ignores this list will demo well and fail in
the office. The roadmap below therefore ends with this as the acceptance
test, not the starting point.

## Compatibility profiles

A **profile** is a complete, named answer to "what world does this app think
it lives in?": loader, API implementation, library set, filesystem view,
registry/config state, and default permissions. Profiles are per-app, not
global — a Linux tool and a legacy Windows accounting app run side by side,
each in its own world, while the desktop itself never "switches mode." The
one button is the user's confirmation of the detected profile (and a way to
override it when detection guesses wrong).

### 1. Native Parsa

ParsaLang apps (`.parsa` source, `PBC1` bytecode) running on the ParsaOS
syscall ABI. This is the only profile that is fully ours: capability-based
permissions, declarative UI, Persian/RTL first-class. Compatibility profiles
exist so users are not locked out of their existing software; native is
where new software should be written. Already real in embryo: the `PBC1`
VM runs in-kernel today (M15), EL0 userspace with syscalls exists (M10).

### 2. Linux

ELF loader + Linux syscall translation layer, in the spirit of what justOS
does for Linux compatibility (and what WSL1 did on Windows): the app issues
Linux syscalls, we translate them onto ParsaOS primitives. On top of that:

- **`.deb` handling:** a `.deb` is an `ar` archive containing
  `control.tar.*` (metadata + dependency declarations) and `data.tar.*`
  (the actual files). Unpacking is easy; the hard part is dependencies —
  resolving them against a library set we ship or fetch, and laying files
  into the app's overlay filesystem so `/usr/lib/...` paths resolve without
  polluting the host. Unpacking covers uncompressed, gzip and (milestone 23,
  in-kernel XZ/LZMA2 decoder `xz.rs`) xz and (milestone 24) zstd members — the
  `data.tar.xz`/`data.tar.zst` real distro `.deb`s use; bzip2 members
  are still rejected honestly.
- **`.tar.gz` / `.tar.xz` / tarballs:** unpack into the sandbox; if it contains ELF
  binaries, run them under this profile; if it is source, we do not pretend
  to build it (no compiler toolchain promise — that is a different project).
- Dynamic linking (milestone 25): the kernel itself is the dynamic
  linker. PT_INTERP programs load, DT_NEEDED libraries are found in
  the profile filesystem (`/lib`, `/usr/lib`, RUNPATH/`$ORIGIN`),
  relocated (RELATIVE/ABS64/GLOB_DAT/JUMP_SLOT/COPY/IRELATIVE, TLS
  TPREL/DTPREL/DTPMOD/TLSDESC), constructors run, and TLS works via
  TPIDR_EL0. The named interpreter (`ld-linux`) is not executed and
  no libc is shipped yet: a real glibc/musl binary still needs its
  libraries present in ramfs and the syscall surface below them.
  Shipping known-good libraries (GPL/LGPL-licensed, compatible with
  our GPL-3.0) remains the pragmatic path; see Licensing. No symbol
  versioning, lazy binding or dlopen yet.

### 3. Windows (modern)

PE loader + Win32 API translation — the Wine approach: reimplement the
Windows API surface (kernel32, user32, gdi32, advapi32/registry, …) on top
of ParsaOS primitives, so the `.exe` runs unmodified without a Windows
license or a Windows kernel. This is the largest single work item in this
document. Wine is ~30 years and millions of lines; we will grow a subset
driven by what target apps actually call, not attempt completeness.

**Licensing (important, and favorable):** Wine is LGPL-2.1-or-later and
ReactOS is GPL-2.0-or-later. ParsaOS is GPL-3.0-or-later. LGPL code can be
combined into a GPL-3.0 work, and GPL-2.0-or-later code can be used under
GPL-3.0 terms — so *studying, adapting, or even vendoring* parts of Wine or
ReactOS is legally possible for us, with attribution in `NOTICE.md` the
same way we credit justOS. Two cautions: (a) any file that is GPL-2.0-**only**
(no "or later") cannot be merged into a GPL-3.0 codebase — check per-file
headers before copying anything; (b) clean-room caution still applies to
*Microsoft's* code and documentation beyond public APIs — we implement
documented behavior, we do not copy Windows. The practical plan is to write
our own layer informed by Wine's behavior and test cases, vendoring only
where it clearly saves months and the license header allows it.

### 4. Legacy Windows 7 profile

Not a separate engine — a **pinned configuration** of the Windows profile:

- 32-bit WoW64-style environment (most legacy business software is 32-bit).
- Frozen library/runtime set: the .NET Framework, VC++ redistributables,
  and DLL versions of that era, never auto-updated. The whole point is that
  nothing changes under the app.
- Old behavior quirks enabled: pre-Windows-8 API semantics where they
  differ, old TLS versions for apps that talk to old servers (explicitly
  flagged to the user as insecure, confined to the sandbox), codepage-1256
  as the ANSI codepage, legacy Persian font set.
- A **registry snapshot** and filesystem state that can be snapshotted and
  rolled back (see Sandboxing), so "it worked yesterday" is restorable.
- No internet by default; LAN access only if the user grants it (database
  server on the office network).

This profile is the direct answer to "the accounting software needs Windows
7": the office keeps the software, loses the unpatched Windows 7 machine.

### 5. DOS / retro (later, maybe)

DOS programs (`.com`, MZ executables, int 21h) are a comparatively small,
well-understood target — DOSBox proves the scope is tractable. Not on the
roadmap until the profiles above exist; listed so the profile mechanism is
designed to admit it.

## Per-app sandboxing

Every non-native app runs in its own profile instance, which is also its
security boundary. Legacy software is, by definition, unpatched software;
it must not get the run of the system.

- **Filesystem overlay.** The app sees its profile's filesystem (a Windows
  app sees `C:\...`, a Linux app sees `/usr/...`) backed by a copy-on-write
  overlay on ParsaFS. The user's real files are visible only through
  explicitly shared folders (e.g. "Documents" mapped in). Uninstalling =
  deleting the overlay. Nothing the app writes can corrupt the host.
- **Capability permissions.** Network (none / LAN / internet), printer,
  USB devices (dongles), clipboard, shared folders — each granted per app,
  shown in plain language at first run, revocable. Default: deny.
- **Snapshot / rollback.** The overlay + registry/config state can be
  snapshotted before an update or on a schedule, and rolled back with one
  click. For accounting data this is the difference between an annoyance
  and a disaster. (ParsaFS today is a whole-ramfs snapshot format, M14;
  per-app overlays need the real filesystem work noted below.)
- **Resource limits.** CPU/memory caps per instance, so a hung legacy app
  cannot take the desktop with it. Our preemptive scheduler (M9) and
  per-process page tables (M10) are the foundation; enforcement is future
  work.

## Detection: magic bytes first, button second

The user should never have to know what a PE file is. When a file is opened:

1. **Sniff magic bytes**, not the extension (extensions lie; headers don't):
   - `7F 45 4C 46` — ELF → Linux profile (read the ELF header for arch:
     x86_64 vs ARM64, 32 vs 64-bit).
   - `4D 5A` ("MZ") + PE signature at the header offset — Windows `.exe`/`.dll`
     → Windows profile; subsystem/age heuristics (imported DLLs, manifest,
     .NET header) suggest modern vs Legacy Win7.
   - `21 3C 61 72 63 68 3E` ("!<arch>") with `debian-binary` member — `.deb`
     → Linux profile with dependency resolution.
   - `1F 8B` gzip, `FD 37 7A 58 5A 00` xz, tar `ustar` at offset 257 —
     archive → unpack in sandbox, then re-detect the contents.
   - `PBC1` — native ParsaLang bytecode → Native profile.
   - `.parsa` source (text; no magic) — Native profile, compile then run.
2. **Suggest, don't silently decide.** The UI shows what was detected in
   plain language ("This looks like a Windows program. Run it in the
   Windows profile?") with one button to confirm and a way to pick a
   different profile. The choice is remembered per app.
3. **Fail honestly.** If the arch needs emulation, or the app is known to
   need a kernel driver, say so *before* launching, not after a crash.

Milestone 16 delivers step 1 in the shell (`file` command): detection and
reporting only, no execution. That is deliberate — detection is cheap,
useful immediately (it also serves the file manager), and forces us to
define the format taxonomy before building loaders on top of it.

## CPU architecture: the second axis

Profiles answer "which OS"; architecture answers "which CPU." ParsaOS
targets **x86_64 and ARM64 natively** (ARM64 working today; x86_64 bring-up
in progress). A binary matching the host arch runs at full speed under its
profile. A mismatched binary needs **user-mode emulation** (QEMU-user
style: translate guest instructions to host, forward syscalls/API calls to
the profile layer).

Honest expectations for emulation:

- Typical office/accounting software: fine. It spends its life waiting for
  keystrokes and disk; even 5–10× slowdown is invisible.
- CPU-bound work (rendering, big recalculations, games): noticeably to
  painfully slower. Dynamic binary translation (JIT) narrows the gap but
  is a project in itself; an interpreter comes first if we do this at all.
- Self-modifying code, exotic SIMD, precise timing loops: may break.
- The common case matters most: most Windows software in the wild is
  x86_64/x86, so on x86_64 hardware the Windows profile is native-speed;
  on ARM64 it is emulated. The UI must say which, before launch.

## Roadmap

Ordered by dependency and by value-per-effort. Effort estimates are honest
ranges for a small team + AI, not promises; each step is independently
useful and shippable.

| # | Step | What it proves | Effort / risk |
|---|------|----------------|---------------|
| 1 | **Detection (M16, done)** — `file` in the shell: magic-byte identification of ELF/PE/deb/gzip/tar/`PBC1`/`.parsa`, arch and bitness reporting | The taxonomy; UI language for "what is this file" | Done. Low risk. |
| 2 | **Linux ELF loader + minimal syscalls (M18, done for static aarch64)** — static ET_EXEC/ET_DYN ELF64 aarch64 loader (PT_LOAD perms, BSS, RELATIVE/RELR relocations, argc/argv/envp/auxv stack) + Linux syscall translation (`read`/`write`/`openat` on ramfs/`brk`/`mmap`/`munmap`/`mprotect`/`uname`/`fstat`/`exit_group`, unknown → `-ENOSYS` logged once) on the M10 EL0 process model; shell `run /hello.elf` | The whole profile mechanism end-to-end: loader → sandbox → syscall translation | Done (static, one process at a time, read-only ramfs). Dynamic linking landed in milestone 25 (kernel as ld.so, see above); remaining: shipped libc, writable overlay filesystem, multiple processes (fork/execve/wait — today one Linux process at a time, those syscalls return -ENOSYS), signals/threads/futex, x86_64 userspace parity. |
| 3 | **`.deb` unpack + dependencies** — parse `control.tar` (unpack done M19 gzip + M23 xz; dependencies still open), resolve deps against a shipped library set, install into the app overlay | Real-world Linux software, not just test binaries | Weeks–months. Risk is dependency hell, not parsing: version pinning and library coverage decide success. |
| 4 | **PE loader + Win32 stubs** — load a simple `.exe`, resolve imports against stub DLLs, implement console-mode Win32 (`WriteConsole`, file I/O, registry reads) until a hello-world and then a small real utility run | The Windows profile exists; import-table-driven stub growth becomes measurable | Months. High risk of scope creep: Win32 is enormous. Discipline: implement only what target apps call, log every unimplemented call. |
| 5 | **Win32 GUI growth + Legacy Win7 profile** — window/message loop mapping onto the ParsaOS GUI (M13), GDI basics, pinned runtime set, registry snapshot/rollback, codepage-1256 + legacy Persian fonts | A real legacy GUI app on screen, typing Persian, state restorable | Months–a year+. Highest risk in the document: GUI semantics, text rendering, and decades of undocumented quirks. This is where Wine's test suite and behavior notes earn their keep. |
| 6 | **Accounting-software test case** — pick one real package, run the full office workflow: install, dongle, database, Persian invoice printing | The vision, proven or honestly bounded | Depends entirely on steps 4–5 and the dongle/printer situation (below). Success here is the project's headline; partial success (runs, prints via PDF export, dongle unsupported) must be reported as partial. |

Cross-cutting prerequisites, in rough order: x86_64 userspace parity with
ARM64 (M10 exists on ARM64 only), a real on-disk filesystem with per-app
overlays (ParsaFS is a snapshot format today), networking stack (for LAN
database access; also a security surface — sandbox defaults matter), USB
host support (dongles, printers), and a printing path (at minimum
render-to-PDF, which sidesteps printer drivers for many workflows).

## What will probably never work perfectly

Saying this plainly is part of the design:

- **Kernel-mode drivers.** Antivirus, some dongle drivers, hardware
  utilities, VPN clients. We will not load Windows/Linux kernel drivers;
  the security and stability cost is the opposite of this project's point.
- **Anti-cheat and DRM that checks for emulation/translation.** By design
  hostile to exactly what we do. Games with kernel anti-cheat are out.
- **Some dongles.** If the lock is a simple USB device speaking a
  user-space protocol, passthrough into the sandbox can work. If it needs
  its kernel driver or timing tricks, it won't. Per-vendor lottery.
- **Bit-exact legacy rendering/printing.** Old GDI text metrics, custom
  Persian fonts with visual-order hacks, printer-driver-specific layout:
  close is achievable, pixel-identical is not guaranteed. PDF export is
  the pragmatic escape hatch.
- **Undocumented behavior apps depend on.** Every long-lived platform has
  bugs that became features. We will find these one app at a time, the way
  Wine has for 30 years. The profile system contains the damage (pin the
  quirk to the Legacy profile, don't infect Native), but it does not
  eliminate the work.

## How this fits ParsaOS today

This is not a from-scratch fantasy; the pieces it builds on exist:

- **EL0 userspace + syscalls (M10) + Linux profile (M18):** per-process
  page tables, W^X, validated user pointers — and since M18 the Linux
  profile is real on that substrate: an aarch64 ELF loader (static
  since M18, dynamically linked since M25 with the kernel as ld.so)
  plus Linux syscall translation, selected per task by a profile
  flag. The remaining Linux work is a shipped libc, a writable
  overlay fs, multiple processes (fork/execve/wait need per-task
  Linux state; today one process at a time), and the long syscall
  tail (signals, threads, futex).
- **ParsaLang + `PBC1` VM (M12/M15):** the Native profile, already running
  in-kernel; detection (M16) treats it as one format among equals, which
  is the point — native wins on merit, not by locking others out.
- **GUI / window manager (M13):** the surface Win32 windows and Linux GUI
  apps will map onto; Persian shaping/RTL (M7) is already correct here,
  which legacy apps will benefit from even if they bring their own fonts.
- **ParsaFS (M14):** persistence exists; per-app overlays and snapshots are
  its next evolution, and the sandbox design above is written against that
  evolution, not against today's snapshot format.
- **x86_64 bring-up:** the architecture axis. Windows-profile-at-native-
  speed requires x86_64 userspace; until then, ARM64 + emulation is the
  honest story, and the UI will say so.

## Principles

1. **Detect automatically, confirm with one button, remember the choice.**
   The user thinks in programs, not formats.
2. **Per-app worlds, never a global mode.** The desktop is always ParsaOS;
   only the app is visiting another OS.
3. **Sandbox by default, capabilities by grant.** Especially for legacy
   software: unpatched means untrusted.
4. **Native first, compatible always.** ParsaLang apps get the best
   integration; foreign apps get a fair, honest bridge.
5. **Say what won't work before it crashes.** Detection results, emulation
   slowdowns, and known-unsupported requirements are shown up front, in
   plain language — Persian included.
