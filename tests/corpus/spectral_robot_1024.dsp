// Robot voice in polar form: every bin keeps its magnitude and gets the same
// fixed phase in every frame. The frames then restart in phase every hop, so
// the output is pitched at the frame rate SR / hop (SR / 256 with N = 1024,
// about 187.5 Hz at 48 kHz) whatever the input pitch. `sp.stft`, latency
// N - 1.
//
// The phase is pi * k rather than 0: zero phase puts each frame's pulse on
// its first sample, where the synthesis window is 0, and most of the sound is
// lost; pi * k moves the pulse to the middle of the frame (about +4 dB
// measured at N = 256).
//
// Checked in crates/compiler/tests/spectral_lib.rs (at N = 32): on a steady
// input the output repeats every hop.
//
// Requires -I libraries and the Faust libraries (analyzers.lib).

sp = library("spectral.lib");
N = 1024;

PI = 3.14159265358979323846;
robot(k, mag, ph) = mag, PI * k;

process = sp.stft(N, sp.polarfx(N, robot));
