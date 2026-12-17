# SPDX-License-Identifier: GPL-3.0-or-later
# Super-VCD (libsvcd).  `make`, `make test`.
CC ?= cc
CFLAGS ?= -O2 -g
# -ffp-contract=off: the value of a real signal's event (svcd_analog_eval)
# is a multiply and an add, each rounded on its own; every reader must get
# the same bits
CFLAGS += -Wall -Wextra -fPIC -Iinclude -Isrc -ffp-contract=off
PREFIX ?= /usr/local
SRCS = src/svcd_util.c src/svcd_cache.c src/svcd_ctl.c src/svcd_writer.c src/svcd_reader.c src/svcd_vlt.c src/svcd_nvc.c src/svcd_nvcw.c src/svcd_spice.c src/svcd_spice_raw.c src/svcd_spice_import.c src/svcd_ring.c src/svcd_index.c src/svcd_diff.c src/svcd_repack.c
OBJS = $(SRCS:src/%.c=build/%.o)

CTL_TESTS = build/ctl_writer build/ctl_lease build/ctl_close_race

# svcdfs (FUSE): built where libfuse 3's headers are (the user's libfuse
# fork's tree by default), linked with the system's libfuse3
FUSE_INC ?= /usr/local/src/libfuse/include
FUSE_CFG ?= /usr/local/src/libfuse/build
FUSE_LIB ?= -l:libfuse3.so.4
SVCDFS = $(if $(wildcard $(FUSE_INC)/fuse.h),build/svcdfs)

all: build/libsvcd.a build/libsvcd.so build/svcd build/svcd-image $(SVCDFS)

# svcd pack/mount/... run it from beside svcd
build/svcd-image: tools/svcd-image
	@mkdir -p build
	cp $< $@
	chmod +x $@

build/svcdfs: tools/svcdfs.c build/libsvcd.a include/svcd_spice.h
	$(CC) $(CFLAGS) -pthread -I$(FUSE_INC) -I$(FUSE_CFG) -o $@ $< build/libsvcd.a $(FUSE_LIB)

build/%.o: src/%.c include/svcd.h include/svcd_vlt.h include/svcd_ring.h include/svcd_nvc.h include/svcd_nvcw.h include/svcd_spice.h include/svcd_index.h include/svcd_diff.h src/svcd_internal.h
	@mkdir -p build
	$(CC) $(CFLAGS) -c -o $@ $<

build/libsvcd.a: $(OBJS)
	ar rcs $@ $^

build/libsvcd.so: $(OBJS)
	$(CC) -shared -o $@ $^

build/svcd: tools/svcd.c build/libsvcd.a include/svcd.h include/svcd_vlt.h include/svcd_nvc.h include/svcd_index.h include/svcd_spice.h include/svcd_diff.h
	$(CC) $(CFLAGS) -o $@ $< build/libsvcd.a

# Control channel test helpers (tests/run-ctl.sh builds its own copies)
build/ctl_%: tests/ctl_%.c build/libsvcd.a include/svcd.h include/svcd_nvc.h
	$(CC) $(CFLAGS) -pthread -o $@ $< build/libsvcd.a

build/nvc_parts: tests/nvc_parts.c build/libsvcd.a include/svcd.h include/svcd_nvc.h
	$(CC) $(CFLAGS) -o $@ $< build/libsvcd.a

# Exact time, the evaluation rule and the record encoders against
# tests/golden/*-vectors.txt (tests/run-ams.sh); the second one has the
# library's 128-bit arithmetic in its portable form, which no compiler
# here would otherwise build
build/eval_vectors: tests/eval_vectors.c build/libsvcd.a include/svcd.h include/svcd_nvc.h
	$(CC) $(CFLAGS) -ffp-contract=off -o $@ $< build/libsvcd.a
build/eval_vectors_2limb: tests/eval_vectors.c src/svcd_util.c include/svcd.h include/svcd_nvc.h src/svcd_internal.h
	$(CC) $(CFLAGS) -ffp-contract=off -DSVCD_NO_INT128 -o $@ tests/eval_vectors.c src/svcd_util.c

# The stores of the analog tests (tests/run-ams.sh, tests/make-ams-fixtures.sh)
build/ams_gen: tests/ams_gen.c build/libsvcd.a include/svcd.h include/svcd_nvc.h include/svcd_nvcw.h
	$(CC) $(CFLAGS) -ffp-contract=off -o $@ $< build/libsvcd.a

# The store layer of format 2 (tests/run-ams.sh)
build/spice_rt: tests/spice_rt.c build/libsvcd.a include/svcd.h include/svcd_nvc.h include/svcd_spice.h
	$(CC) $(CFLAGS) -o $@ $< build/libsvcd.a -lm

# Pairs of runs with known differences (tests/run-diff.sh)
build/diff_gen: tests/diff_gen.c build/libsvcd.a include/svcd.h include/svcd_nvc.h include/svcd_nvcw.h
	$(CC) $(CFLAGS) -ffp-contract=off -o $@ $< build/libsvcd.a

build/store2: tests/store2.c build/libsvcd.a include/svcd.h
	$(CC) $(CFLAGS) -o $@ $< build/libsvcd.a

test: all $(CTL_TESTS) build/nvc_parts build/ams_gen build/eval_vectors build/eval_vectors_2limb build/store2 build/spice_rt build/diff_gen
	tests/run-ctl.sh
	tests/run-vlt-ctl.sh
	tests/run-live.sh
	tests/run-cache.sh
	tests/run-ams.sh
	tests/run-spice.sh
	tests/run-import.sh
	tests/run-diff.sh
	tests/run-compat.sh
	tests/run-index.sh
	tests/run-image.sh
	tests/run-verilator.sh

bench: all
	tests/bench-vortex.sh 1 4

clean:
	rm -rf build

.PHONY: all test bench clean
