// 1 kHz, and beside it 3 kHz (turn = 0), the same 1 kHz (1) or its opposite (-1):
// what the mean of the outputs hides
SR = fconstant(int fSamplingFreq, <math.h>);
time = (+(1) ~ _) - 1;
osc(f) = sin(6.283185307179586 * f * time / SR);
turn = hslider("turn", 0, -1, 1, 0.5);
process = osc(1000) * 0.5, (osc(1000) * turn + osc(3000) * 0.5 * (1 - abs(turn))) * 0.5;
