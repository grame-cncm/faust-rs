// optimizers.lib: `lm_N_clocked` (version 0.12.0) at the bottom of a valley.
// Two parameters that compensate each other: Rosenbrock's valley, long, bent
// and nearly flat, as the two residuals `10 (b - a^2)` and `1 - a`, whose sum of
// squares is 0 at (1, 1) only. From the usual start (-1.2, 1), `lm_N_clocked`
// is there after 35 frames of 64 samples; Adam on the same loss and the same
// frames, at a rate of 0.02, is still far away after 100. The residuals do not depend
// on time: every frame is the same experiment, as `lm_N_clocked` asks.
//
// Outputs: the two parameter errors of `lm_N_clocked`, then those of Adam.
// Convergence: the first two -> 0.
import("stdfaust.lib");
op = library("optimizers.lib");

clock = (ba.time % 64) == 63;
residuals(a, b) = 10.0 * (b - a * a), 1.0 - a;
loss(a, b) = residuals(a, b) : (_ <: *), (_ <: *) : +;
start = (-1.2, 1.0);
errors = -(1.0), -(1.0);

process = (op.lm_N_clocked(2, clock, residuals, 0.01, -4, 4, start, 0) : errors),
          (op.descend_N_fad_clocked(2, clock, loss, op.adam_g(0.02, 0.9, 0.999, 1e-8), -4, 4, start, 0) : errors);
