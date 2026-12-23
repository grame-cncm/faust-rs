// Eight harmonics whose pitch and level move: the vibrato is `depth` cents at
// `rate` Hz, the tremolo a gain of 1 +/- `swing` at 3 Hz.
import("mini.lib");
freq = hslider("freq", 220, 20, 5000, 0.01);
depth = hslider("depth", 25, 0, 100, 0.01);
rate = hslider("rate", 6, 0.1, 30, 0.01);
swing = hslider("swing", 0.2, 0, 1, 0.001);
f = freq * pow(2.0, depth * osc(rate) / 1200.0);
tone(p) = sum(k, 8, sin(6.283185307179586 * (k + 1) * p) / (k + 1));
process = tone(phasor(f)) * 0.2 * (1.0 + swing * osc(3.0));
