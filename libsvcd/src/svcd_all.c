/* SPDX-License-Identifier: GPL-3.0-or-later
 * SPDX-FileCopyrightText: 2026 D. Kevin Cameron
 *
 * The whole library as one translation unit, for embedding (the Verilator
 * runtime includes this from verilated_vcd_c.cpp, so models need no extra
 * sources or link flags).  Compiles as C or C++.
 */
#include "svcd_util.c"
#include "svcd_cache.c"
#include "svcd_ctl.c"
#include "svcd_writer.c"
#include "svcd_reader.c"
#include "svcd_vlt.c"
#include "svcd_nvc.c"
#include "svcd_nvcw.c"
#include "svcd_spice.c"
#include "svcd_spice_raw.c"
#include "svcd_ring.c"
#include "svcd_index.c"
