KLIB = target/aarch64-unknown-none-softfloat/release/libkrust.a
BOARD ?= qemu

KERNEL_BASE_qemu = 0x40080000
KERNEL_BASE_pi4  = 0x80000

FEATURES_qemu =
FEATURES_pi4  = --no-default-features --features pi4

all:
	mkdir -p bin
	clang --target=aarch64-none-elf -c kernel/src/boot.S -o bin/boot.o
	KRUST_GIT=$$(git describe --always --dirty) cargo build -p krust --release \
		--target aarch64-unknown-none-softfloat $(FEATURES_$(BOARD))
	aarch64-elf-gcc -nostdlib -Wl,--defsym=KERNEL_BASE=$(KERNEL_BASE_$(BOARD)) \
		-T kernel/src/linker.ld \
		-Wl,-Map=bin/kernel.map -Wl,--orphan-handling=warn \
		bin/boot.o $(KLIB) -o bin/kernel.elf

qemu: all
	qemu-system-aarch64 \
    -machine virt,gic-version=2 \
    -cpu cortex-a57 \
    -m 128M \
	-smp 4 \
    -serial stdio \
    -display none \
    -monitor tcp:127.0.0.1:4444,server,nowait \
    -kernel bin/kernel.elf

clean:
	rm -f *.o *.elf *.map *.dtb *.dts *.a
	rm -rf bin/

dtb:
	qemu-system-aarch64 \
    -machine virt,dumpdtb=virt.dtb \
    -cpu cortex-a72
	dtc -I dtb -O dts virt.dtb > virt.dts
