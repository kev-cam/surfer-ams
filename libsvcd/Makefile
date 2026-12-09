# SPDX-License-Identifier: GPL-3.0-or-later
# Super-VCD (libsvcd).  `make`, `make test`.
CC ?= cc
CFLAGS ?= -O2 -g
CFLAGS += -Wall -Wextra -fPIC -Iinclude -Isrc
PREFIX ?= /usr/local
SRCS = src/svcd_util.c src/svcd_cache.c src/svcd_writer.c src/svcd_reader.c src/svcd_vlt.c src/svcd_nvc.c src/svcd_ring.c src/svcd_index.c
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

test: all
	tests/run-live.sh
	tests/run-cache.sh
	tests/run-index.sh
	tests/run-verilator.sh

bench: all
	tests/bench-vortex.sh 1 4

clean:
	rm -rf build

.PHONY: all test bench clean
