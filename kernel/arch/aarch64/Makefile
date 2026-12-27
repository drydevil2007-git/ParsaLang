KERNEL := target/aarch64-unknown-none/release/parsaos-aarch64
QEMU   ?= qemu-system-aarch64
export PATH := $(HOME)/.cargo/bin:$(PATH)

all: build

build:
	cargo build --release

run: build
	$(QEMU) -machine virt -cpu cortex-a72 -m 512M -nographic \
		-device ramfb -device virtio-keyboard-device -device virtio-tablet-device -serial mon:stdio -kernel $(KERNEL)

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

# Inject pointer events via QMP input-send-event (click outside the
# button, then 3 clicks inside), capture serial evidence + screenshots
# (your_files/parsaos-m8.png, docs/screenshot-m8.png)
test-mouse: build
	python3 mouse_test.py

# Drive the ramfs shell via sendkey (help/ls/cat/echo سلام/write/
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
# same image loads it and cats the file back; asserts serial + magic
test-blk: build
	python3 blk_test.py

# Drive the milestone-15 ParsaLang VM via the shell `parsa` command,
# assert serial [parsa] output and save docs/screenshot-m15.png
test-parsa: build
	python3 parsa_test.py

# Host-side ParsaLang compiler + reference VM tests and sample run
test-lang:
	cd ../../../lang && cargo test
	cd ../../../lang && cargo run --quiet --bin parsac -- examples/hello.parsa --run

# Boot with ramfb, screendump after ~3.5s, save docs/screenshot-m4.png
screenshot: build
	python3 screenshot.py

clean:
	cargo clean
