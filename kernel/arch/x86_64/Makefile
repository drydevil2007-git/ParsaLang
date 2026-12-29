.PHONY: build run test test-desktop clean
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
clean:
	cargo clean
