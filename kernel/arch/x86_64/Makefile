.PHONY: build run test test-desktop boot-image test-bios iso test-iso clean
export PATH := $(HOME)/.cargo/bin:$(PATH)

build:
	@if [ ! -f ../../../apps/hello-windows/hello.exe ]; then python3 ../../../tools/build_hello_exe.py; fi
	@if [ ! -f ../../../apps/hello-windows/wingui.exe ]; then python3 ../../../tools/build_win_fixtures.py; fi
	cargo build --release
run: build
	qemu-system-x86_64 -kernel target/x86_64-unknown-none/release/parsaos-x86_64 -nographic -serial mon:stdio
test: build
	timeout 5 qemu-system-x86_64 -kernel target/x86_64-unknown-none/release/parsaos-x86_64 -nographic -serial file:qemu.log -display none || true
	grep -q "ParsaOS x86_64: hello" qemu.log && grep -q "tick 3" qemu.log && echo "x86_64 test PASS"
test-desktop: build
	python3 desktop_test.py
# Milestone 29: bare-metal boot — BIOS disk image (own MBR + stage2
# loader, VBE framebuffer, multiboot info) and GRUB multiboot ISO.
boot-image: build
	python3 ../../../tools/build_boot_image.py target/x86_64-unknown-none/release/parsaos-x86_64 target/parsaos-boot.img
test-bios: boot-image
	python3 bios_test.py
iso: build
	sh ../../../tools/make_iso.sh
test-iso: iso
	python3 bios_test.py target/parsaos.iso
clean:
	cargo clean
