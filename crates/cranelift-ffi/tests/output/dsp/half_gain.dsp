// gain.dsp with a shorter range: it refuses, or clamps, what gain.dsp takes.
process = _ * hslider("gain", 0.25, 0, 0.5, 0.001);
