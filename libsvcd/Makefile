# SPDX-License-Identifier: GPL-3.0-or-later
# Super-VCD (libsvcd).  `make`, `make test`.
CC ?= cc
CFLAGS ?= -O2 -g
CFLAGS += -Wall -Wextra -fPIC -Iinclude -Isrc
PREFIX ?= /usr/local
SRCS = src/svcd_util.c src/svcd_writer.c src/svcd_reader.c src/svcd_vlt.c src/svcd_nvc.c src/svcd_ring.c src/svcd_index.c
OBJS = $(SRCS:src/%.c=build/%.o)

all: build/libsvcd.a build/libsvcd.so build/svcd

build/%.o: src/%.c include/svcd.h include/svcd_vlt.h include/svcd_ring.h include/svcd_nvc.h include/svcd_index.h src/svcd_internal.h
	@mkdir -p build
	$(CC) $(CFLAGS) -c -o $@ $<

build/libsvcd.a: $(OBJS)
	ar rcs $@ $^

build/libsvcd.so: $(OBJS)
	$(CC) -shared -o $@ $^

build/svcd: tools/svcd.c build/libsvcd.a
	$(CC) $(CFLAGS) -o $@ $< build/libsvcd.a

# Preload for stock Verilator model binaries (no rebuild): needs the
# headers of the Verilator the models were built with, and ldx's x86-64
# entry patching.
CXX ?= c++
VERILATOR_ROOT ?= /usr/local/src/verilator
LDX_X86 ?= /usr/local/src/ldx/examples/x86-runtime
PRELOAD_CXXFLAGS = -std=gnu++17 -O2 -g -fPIC -fno-access-control -fvisibility=hidden \
	-Wall -Wno-unused-parameter -Iinclude -I$(VERILATOR_ROOT)/include -I$(VERILATOR_ROOT)/include/vltstd -I$(LDX_X86)

preload: build/libsvcd-vlt-preload.so

build/ldx_hook_x86.o: $(LDX_X86)/ldx_hook_x86.c $(LDX_X86)/ldx_hook_x86.h
	@mkdir -p build
	$(CC) -O2 -g -fPIC -fvisibility=hidden -c -o $@ $<

build/svcd_preload.o: verilator/preload/svcd_preload.cpp include/svcd.h include/svcd_vlt.h include/svcd_ring.h $(VERILATOR_ROOT)/include/verilated_vcd_c.h $(VERILATOR_ROOT)/include/verilated_config.h
	@mkdir -p build
	$(CXX) $(PRELOAD_CXXFLAGS) -c -o $@ $<

build/libsvcd-vlt-preload.so: build/svcd_preload.o build/ldx_hook_x86.o $(OBJS)
	$(CXX) -shared -Wl,--exclude-libs,ALL -o $@ $^ -ldl
	@if nm -u -C $@ | grep -E 'Verilat|Vl[A-Z]' ; then echo "preload: references the runtime by name (above); it must find them through the symbol table" >&2; rm -f $@; exit 1; fi

test: all
	tests/run-index.sh
	tests/run-verilator.sh

bench: all
	tests/bench-vortex.sh 1 4

clean:
	rm -rf build

.PHONY: all test bench clean preload
