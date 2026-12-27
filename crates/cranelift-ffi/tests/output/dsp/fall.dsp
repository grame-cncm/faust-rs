// 440 Hz that takes `t60` seconds to fall by 60 dB, and beside it `two` times
// 4 kHz that takes 0.2 s: one decay, or two at once
SR = fconstant(int fSamplingFreq, <math.h>);
time = ((+(1) ~ _) - 1) / SR;
osc(f) = sin(6.283185307179586 * f * time);
fall(seconds) = pow(10.0, -3.0 * time / seconds);
t60 = hslider("t60", 4, 0.01, 100, 0.01);
two = hslider("two", 0, 0, 1, 0.01);
process = osc(440) * fall(t60) * 0.5 + two * osc(4000) * fall(0.2) * 0.5;
