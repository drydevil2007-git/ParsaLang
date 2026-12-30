KERNEL := target/aarch64-unknown-none/release/parsaos-aarch64
QEMU   ?= qemu-system-aarch64
export PATH := $(HOME)/.cargo/bin:$(PATH)

all: build

build:
	@if [ ! -f ../../../apps/hello-linux/hello.elf ]; then sh ../../../tools/build_hello_elf.sh; fi
	@if [ ! -f ../../../apps/hello-dyn/hello-dyn.elf ] || [ ! -f ../../../apps/hello-dyn/libparsa.so ] || [ ! -f ../../../apps/hello-dyn/libparsa-base.so ]; then sh ../../../tools/build_hello_dyn.sh; fi
	@if [ ! -f ../../../apps/packages/hello-parsa.deb ] || [ ! -f ../../../apps/packages/parsa-runtime_1.0_all.deb ]; then python3 ../../../tools/build_sample_packages.py; fi
	@if [ ! -f ../../../apps/licenses/parsa-dongle.lic ] || [ ! -f ../../../apps/licenses/parsa-dongle-bad.lic ]; then python3 ../../../tools/build_licenses.py; fi
	cargo build --release

run: build
	$(QEMU) -machine virt -cpu cortex-a72 -m 512M -nographic \
		-device ramfb -device virtio-keyboard-device -device virtio-tablet-device -serial mon:stdio -kernel $(KERNEL)

# Persistent disk for ParsaFS (milestone 14): 16 MiB raw image,
# created once; `sync` in the shell snapshots ramfs onto it and the
# next boot restores it. Delete parsaos.img to start fresh.
parsaos.img:
	dd if=/dev/zero of=parsaos.img bs=1M count=16

run-blk: build parsaos.img
	$(QEMU) -machine virt -cpu cortex-a72 -m 512M -nographic \
		-device ramfb -device virtio-keyboard-device -device virtio-tablet-device \
		-device virtio-blk-device,drive=hd0 -drive if=none,file=parsaos.img,format=raw,id=hd0 \
		-serial mon:stdio -kernel $(KERNEL)

# Non-interactive evidence run: 7s timeout (>=5 one-second ticks,
# interleaved [task A/B/C] counter lines from the preemptive
# scheduler, and since milestone 10 the EL0 user evidence: hello/pid
# via svc, -EFAULT rejection, pid 1 exit(42), pid 2 EL0 data abort
# killed, ticks continuing after), serial captured to qemu.log
test: build
	-timeout 7 $(QEMU) -machine virt -cpu cortex-a72 -m 512M -nographic \
		-device ramfb -device virtio-keyboard-device -device virtio-tablet-device -serial file:qemu.log -kernel $(KERNEL)
	cat qemu.log

# Verify the synchronous-exception handler (BRK) prints ESR/FAR/ELR.
test-sync:
	cargo build --release --features sync-test
	-timeout 3 $(QEMU) -machine virt -cpu cortex-a72 -m 512M -nographic \
		-device ramfb -device virtio-keyboard-device -device virtio-tablet-device -serial file:qemu-sync.log -kernel $(KERNEL)
	cat qemu-sync.log
	cargo build --release

# Inject keys via monitor sendkey (hi, Alt+Shift, سلام دنیا ۱۲۳ می‌خواهم,
# Enter), capture serial evidence + screenshots (your_files/parsaos-m7.png,
# docs/screenshot-m7.png)
test-keyboard: build
	python3 keyboard_test.py

# Inject pointer events via QMP input-send-event (milestone-13
# desktop: focus/drag windows), capture serial evidence + screenshot
# (your_files/parsaos-m8.png; historical docs/screenshot-m8.png kept)
test-mouse: build
	python3 mouse_test.py

# Drive the ramfs shell in the GUI terminal via sendkey (help/ls/cat/echo سلام/write/
# uname/uptime/backspace/clear), assert serial evidence, capture
# screenshots (your_files/parsaos-m11.png, docs/screenshot-m11.png)
test-shell: build
	python3 shell_test.py

# Drive the milestone-13 desktop: QMP pointer (focus/drag/close viewer,
# focus/drag terminal) + HMP sendkey shell commands (help/ls/cat/echo
# سلام/open/write/cat/windows/uname/uptime), assert serial evidence and
# save docs/screenshot-m13.png
test-gui: build
	python3 gui_test.py

# Two-boot virtio-blk persistence test: fresh 1 MiB raw disk, boot 1
# writes /notes/persist.txt + sync (ParsaFS1 snapshot), boot 2 on the
# same image loads it and cats the file back; boot 3 repeats with the
# modern transport. Asserts serial + magic, saves screenshot-m14.png
test-blk: build
	python3 blk_test.py

# Drive the milestone-15 ParsaLang VM via the shell `parsa` command,
# assert serial [parsa] output and save docs/screenshot-m15.png
test-parsa: build
	python3 parsa_test.py

# Drive milestone-16 part 2 via the shell: `run /hello.pbc` executes
# bytecode from ramfs, `file` detects ELF/PE/deb/tar.gz/tar/PBC1/
# .parsa/text/unknown + compat profile; assert serial evidence and
# save your_files/parsaos-m16.png
test-file: build
	python3 file_test.py

# Drive milestone-18 Linux ELF profile via the shell: `run
# /hello.elf world` loads the seeded static aarch64 PIE as an EL0
# process (Linux syscalls: write/uname/brk/mmap/read/fstat/...),
# exit code 7 reported, second run after reap; assert serial
# evidence and save docs/screenshot-m18.png
test-elf: build
	python3 elf_test.py

# Milestone 25: dynamic linking via shell: `run /hello-dyn.elf`
# loads PT_INTERP program + libparsa.so (/lib) + libparsa-base.so
# (/usr/lib, transitive) with the kernel as ld.so; assert serial
# evidence and save docs/screenshot-m25.png
test-dyn: build
	python3 dyn_test.py

# Milestone 19: deb/tar.gz install via shell (traversal + symlink refused)
test-pkg: build
	python3 pkg_test.py

# Host-side package decoder tests (inflate + xz + pkg incl. zstd,
# milestones 19/23/24): exact kernel sources compiled for the host
test-pkg-host:
	sh ../../../tools/test_pkg_host.sh

# Milestone 21: settings window + minimize/restore via QMP pointer
test-settings: build
	python3 settings_test.py

# Milestone 27: SQL database + ParsaFS persistence, PDF printing, signed
# license dongle (two boots on a 1 MiB virtio-blk disk)
test-m27: build
	python3 m27_test.py

# Host tests for M27 modules (sha256/rsa/db/dongle/print)
test-m27-host:
	sh ../../../tools/test_m27_host.sh

# Milestone 28: virtio-net + IPv4/ICMP/DNS/TCP/HTTP + HTML browser window
# (drives a host HTTP server through QEMU user networking)
test-m28: build
	python3 m28_test.py

# Host tests for M28 modules (netstack protocols + browser HTML/layout)
test-m28-host:
	sh ../../../tools/test_m28_host.sh

# Milestone 29: virtio-snd tone playback + PCIe xHCI USB HID keyboard
# (drives the shell over USB and checks the WAV output)
test-m29: build
	python3 m29_test.py

# Host tests for M29 modules (audio tone synthesis + USB HID reports)
test-m29-host:
	sh ../../../tools/test_m29_host.sh

# Milestone 30: App Store (catalog, install/remove, GUI window) and
# signed system updates (checksum, RSA signature, rollback)
test-m30: build
	python3 m30_test.py

# Host tests for M30 modules (store catalog + update bundles)
test-m30-host:
	sh ../../../tools/test_m30_host.sh

# Host-side ParsaLang tests: M12 interpreter + M15 compiler/reference
# VM, plus a parsac compile+run of the sample app
test-lang:
	cd ../../../lang && cargo test
	cd ../../../lang && cargo run --quiet --bin parsac -- examples/hello.parsa --run

# Boot with ramfb, screendump after ~3.5s, save docs/screenshot-m4.png
screenshot: build
	python3 screenshot.py

clean:
	cargo clean
