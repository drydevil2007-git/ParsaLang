.PHONY: build run test test-desktop test-hda test-usb boot-image test-bios iso test-iso test-iso-uefi clean
export PATH := $(HOME)/.cargo/bin:$(PATH)

build:
	@if [ ! -f ../../../apps/hello-windows/hello.exe ]; then python3 ../../../tools/build_hello_exe.py; fi
	@if [ ! -f ../../../apps/hello-windows/wingui.exe ]; then python3 ../../../tools/build_win_fixtures.py; fi
	cargo build --release
# QEMU -kernel cannot load an ELF64 multiboot image, so the -kernel tests
# boot a copy with the .multiboot section stripped (QEMU then uses the Xen
# note entry, as before M29). GRUB/ISO boots the real kernel file, whose
# multiboot header must stay in the first 8 KiB (linker.ld KEEP).
qemu-kernel: build
	objcopy -R .multiboot target/x86_64-unknown-none/release/parsaos-x86_64 target/parsaos-x86_64-qemu
run: qemu-kernel
	qemu-system-x86_64 -kernel target/parsaos-x86_64-qemu -nographic -serial mon:stdio
test: qemu-kernel
	timeout 5 qemu-system-x86_64 -kernel target/parsaos-x86_64-qemu -nographic -serial file:qemu.log -display none || true
	grep -q "ParsaOS x86_64: hello" qemu.log && grep -q "tick 3" qemu.log && echo "x86_64 test PASS"
test-desktop: qemu-kernel
	python3 desktop_test.py
test-hda: qemu-kernel
	python3 hda_test.py
test-usb: qemu-kernel
	python3 usb_test.py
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
test-iso-uefi: iso
	python3 bios_test.py --uefi target/parsaos.iso
clean:
	cargo clean
