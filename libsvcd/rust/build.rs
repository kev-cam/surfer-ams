// SPDX-License-Identifier: GPL-3.0-or-later
// The reading half of libsvcd (no writer: it needs fork, mremap).
fn main() {
    let c = "..";
    for f in [
        "src/svcd_util.c",
        "src/svcd_cache.c",
        "src/svcd_ctl.c",
        "src/svcd_reader.c",
        "src/svcd_nvc.c",
        "src/svcd_vlt.c",
        "src/svcd_spice_raw.c",
        "src/svcd_diff.c",
    ] {
        println!("cargo:rerun-if-changed={c}/{f}");
    }
    for f in [
        "include/svcd.h",
        "include/svcd_nvc.h",
        "include/svcd_vlt.h",
        "include/svcd_spice.h",
        "include/svcd_diff.h",
        "src/svcd_internal.h",
    ] {
        println!("cargo:rerun-if-changed={c}/{f}");
    }
    cc::Build::new()
        .files(
            [
                "src/svcd_util.c",
                "src/svcd_cache.c",
                "src/svcd_ctl.c",
                "src/svcd_reader.c",
                "src/svcd_nvc.c",
                "src/svcd_vlt.c",
                "src/svcd_spice_raw.c",
                "src/svcd_diff.c",
            ]
            .map(|f| format!("{c}/{f}")),
        )
        .include(format!("{c}/include"))
        .include(format!("{c}/src"))
        .define("_GNU_SOURCE", None)
        .warnings(false)
        .compile("svcd");
    println!("cargo:rustc-link-lib=dl");
}
