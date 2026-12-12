// A low-pass whose cutoff a 0.5 Hz LFO moves: not time-invariant. After 24000
// frames of --settle at 48 kHz the LFO is at its peak, where a shift of 37
// frames does not see it move; the long shifts of --freqresp do.
import("mini.lib");
process = lowpass1(1000.0 + 500.0 * osc(0.5));
