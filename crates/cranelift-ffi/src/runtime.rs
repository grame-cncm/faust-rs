//! The FIR-derived runtime descriptor, now in
//! `codegen::backends::runtime_descriptor` so the LLVM FFI shares it; this
//! module keeps the paths the Cranelift factory and instances use.

pub(crate) use codegen::backends::runtime_descriptor::{
    RuntimeDescriptor, RuntimeFieldInit, RuntimeUiItem, build_runtime_descriptor,
};

#[cfg(test)]
mod tests {
    use compiler::{Compiler, SignalFirLane};

    use super::build_runtime_descriptor;

    #[test]
    fn runtime_descriptor_tracks_sample_rate_fields() {
        std::thread::Builder::new()
            .name("runtime-descriptor-test".to_owned())
            .stack_size(64 * 1024 * 1024)
            .spawn(|| {
                let compiler = Compiler::new();
                // Keep this test self-contained instead of depending on
                // `stdfaust.lib` being installed on the CI runner.
                let source_name = "runtime_descriptor_sample_rate.dsp";
                let source = r#"
SR = fconstant(int fSamplingFreq, <math.h>);
process = min(SR, 192000.0) / 48000.0 : float;
"#;
                let fir = compiler
                    .compile_source_to_fir_with_lane(
                        source_name,
                        source,
                        SignalFirLane::TransformFastLane,
                    )
                    .expect("sample-rate source should lower to FIR");
                let runtime = build_runtime_descriptor(&fir.store, fir.module)
                    .expect("runtime descriptor builds");

                assert_eq!(runtime.sample_rate_fields, vec!["fSampleRate"]);
            })
            .expect("spawn runtime descriptor test")
            .join()
            .expect("runtime descriptor test should finish");
    }
}
