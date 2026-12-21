// SPDX-License-Identifier: GPL-3.0-or-later
// Drives vlt_types.sv: a clock of period 10 ns (1000 ticks of 10 ps), a
// dump at every edge and one in the middle of each half period where
// nothing changes (the stock VCD keeps its timestamp: nothing to rewind
// unless the buffer has it alone).
#include "Vvlt_types.h"
#include "verilated.h"
#include "verilated_vcd_c.h"
#include <memory>

int main(int argc, char** argv) {
    const std::unique_ptr<VerilatedContext> ctx{new VerilatedContext};
    ctx->commandArgs(argc, argv);
    ctx->traceEverOn(true);
    const std::unique_ptr<Vvlt_types> top{new Vvlt_types{ctx.get()}};
    const std::unique_ptr<VerilatedVcdC> tfp{new VerilatedVcdC};
    top->trace(tfp.get(), 99);
    tfp->open(argc > 1 ? argv[1] : "vlt_types.vcd");
    top->clk = 0;
    while (!ctx->gotFinish()) {
        top->eval();
        tfp->dump(ctx->time());
        ctx->timeInc(250);
        tfp->dump(ctx->time());
        ctx->timeInc(250);
        top->clk = !top->clk;
    }
    tfp->close();
    top->final();
    return 0;
}
