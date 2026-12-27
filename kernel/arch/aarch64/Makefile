KERNEL := target/aarch64-unknown-none/release/parsaos-aarch64
QEMU   ?= qemu-system-aarch64
export PATH := $(HOME)/.cargo/bin:$(PATH)

all: build

build:
	cargo build --release

run: build
	$(QEMU) -machine virt -cpu cortex-a72 -m 512M -nographic \
		-device ramfb -device virtio-keyboard-device -serial mon:stdio -kernel $(KERNEL)

# Non-interactive evidence run: 7s timeout (1s tick => >=5 ticks),
# serial captured to qemu.log
test: build
	-timeout 7 $(QEMU) -machine virt -cpu cortex-a72 -m 512M -nographic \
		-device ramfb -device virtio-keyboard-device -serial file:qemu.log -kernel $(KERNEL)
	cat qemu.log

# Verify the synchronous-exception handler (BRK) prints ESR/FAR/ELR.
test-sync:
	cargo build --release --features sync-test
	-timeout 3 $(QEMU) -machine virt -cpu cortex-a72 -m 512M -nographic \
		-device ramfb -device virtio-keyboard-device -serial file:qemu-sync.log -kernel $(KERNEL)
	cat qemu-sync.log
	cargo build --release

# Inject keys via monitor sendkey (hi, Alt+Shift, سلام, Enter),
# capture serial evidence + screenshot to ~/workspace/your_files/parsaos-m6.png
test-keyboard: build
	python3 keyboard_test.py

# Boot with ramfb, screendump after ~3.5s, save docs/screenshot-m4.png
screenshot: build
	python3 screenshot.py

clean:
	cargo clean
