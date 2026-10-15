// spectral.lib: every public function instantiated through the `#### Test`
// entry of its documentation, so the documented examples are compiled by the
// test suite. Generated from the library documentation, and checked against
// it by crates/compiler/tests/library_docs.rs: regenerate when a Test entry
// changes.
//
// Requires -I libraries and the Faust libraries (analyzers.lib).
//
// Outputs: the outputs of every Test entry, in library order.

sp = library("spectral.lib");

rfft_test = par(i, 8, sin(i)) : sp.rfft(8);
irfft_test = par(i, 10, i) : sp.irfft(8);
polar_test = sp.polar(1, 1);
polar_modulated_test = sp.polar(cos(t), sin(t)) with { t = (+(0.01) ~ _); };
cart_test = sp.cart(1, 0.5);
cart_modulated_test = sp.cart(1, (+(0.01) ~ _));
topolar_test = par(i, 10, i) : sp.topolar(8);
tocart_test = par(i, 10, i) : sp.tocart(8);
polarfx_test = par(i, 10, i) : sp.polarfx(8, \(k, m, p).(m * 0.5, p));
princarg_test = sp.princarg(7.0);
princarg_modulated_test = sp.princarg((+(0.1) ~ _));
stft_hop_test = sp.stft_hop(1024);
bin_advance_test = sp.bin_advance(1024, 3);
hann_test = par(i, 8, 1) : sp.hann(8);
stft_test = (+(0.05) ~ _) : sin : sp.stft(16, sp.polarfx(16, \(k, m, p).(m, 0)));
stft_with_test = (+(0.05) ~ _) : sin : sp.stft_with(16, sp.rfft(16), sp.irfft(16), sp.polarfx(16, \(k, m, p).(m, 0)));
stft2_test = a, b : sp.stft2(16, par(k, 9, \(ra, ia, rb, ib).(ra, ib)))
with { a = (+(0.05) ~ _) : sin; b = (+(0.11) ~ _) : sin; };
stft2_with_test = a, b : sp.stft2_with(16, sp.rfft(16), sp.irfft(16), par(k, 9, \(ra, ia, rb, ib).(ra, ib)))
with { a = (+(0.05) ~ _) : sin; b = (+(0.11) ~ _) : sin; };

process = rfft_test, irfft_test, polar_test, polar_modulated_test, cart_test, cart_modulated_test, topolar_test, tocart_test, polarfx_test, princarg_test, princarg_modulated_test, stft_hop_test, bin_advance_test, hann_test, stft_test, stft_with_test, stft2_test, stft2_with_test;
