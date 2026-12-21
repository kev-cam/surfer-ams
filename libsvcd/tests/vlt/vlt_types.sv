// SPDX-License-Identifier: GPL-3.0-or-later
// The Verilator fixture of rust/tests/compare.rs (tests/make-vlt-fixture.sh):
// every kind of value the drop-in records, a $timescale of 10 ps, and two
// instances whose signals Verilator traces under one code.
`timescale 1ns / 10ps
module sub (
    input logic clk,
    input logic [7:0] x
);
    logic [7:0] y;
    assign y = x ^ 8'h5a;
endmodule

module vlt_types (
    input logic clk
);
    logic [7:0] cnt = 0;
    logic bitv = 0;
    logic [4:0] s5 = 0;            // C
    logic [15:0] s16 = 16'h8001;   // S
    logic [31:0] w32 = 1;          // I
    logic [32:0] q33 = 0;          // Q
    logic [63:0] q64 = 64'h8000_0000_0000_0001;
    logic [99:0] w100 = 1;         // W
    real r = 0.0;
    event ev;
    logic quiet = 0;               // changes once

    sub u1 (.clk(clk), .x(cnt));
    sub u2 (.clk(clk), .x(cnt));

    always @(posedge clk) begin
        cnt <= cnt + 1;
        bitv <= ~bitv;
        s5 <= s5 + 5'd3;
        s16 <= {s16[14:0], s16[15]};
        w32 <= w32 * 32'd3 + 32'd1;
        q33 <= q33 + 33'h1_0000_0001;
        q64 <= {q64[62:0], q64[63]} ^ {56'h0, cnt};
        w100 <= {w100[98:0], w100[99]} ^ {92'h0, cnt};
        r <= r * -1.5 + 0.25;
        if (cnt[2:0] == 3'd5) -> ev;
        if (cnt == 8'd100) quiet <= 1;
        if (cnt == 8'd150) $finish;
    end
endmodule
