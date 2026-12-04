//! The URL handed to `addSoundfile`: C++ `prepareURL` applied to the `url`
//! metadata or, without one, to the label
//! (`InstructionsCompiler::generateWidgetCode`).
//!
//! Found by `scripts/powered_by_faust_diff.py --impulse` on
//! DawDreamer `tests/faust_dsp/soundfile.dsp` and eurorack-blocks
//! `test/faust3/Faust.dsp`: faust-rs passed `""` for `soundfile("foo", 2)`,
//! so `SoundUI` fell back to the silent `defaultsound` where C++ Faust reads
//! the file `foo`.

use codegen::backends::cpp::CppOptions;
use compiler::Compiler;

fn cpp(source: &str) -> String {
    Compiler::new()
        .compile_source_to_cpp("mydsp", source, &CppOptions::default())
        .expect("compiles to C++")
}

#[test]
fn a_soundfile_without_url_metadata_is_named_by_its_label() {
    let out = cpp(r#"process = 0, 0 : soundfile("foo", 2) : !, !, _, _;"#);
    assert!(
        out.contains(r#"ui_interface->addSoundfile("foo", "{'foo'}", &fSoundfile0);"#),
        "{out}"
    );
    let json = Compiler::new()
        .compile_source_to_json(
            "mydsp",
            r#"process = 0, 0 : soundfile("foo", 2) : !, !, _, _;"#,
        )
        .expect("compiles to JSON");
    assert!(!json.contains(r#""url": """#), "{json}");
}

#[test]
fn url_metadata_is_normalized_as_cpp() {
    let out =
        cpp(r#"process = 0, 0 : soundfile("bar[url:{ 'a b.wav' ; 'c.wav' }]", 2) : !, !, _, _;"#);
    assert!(
        out.contains(r#"ui_interface->addSoundfile("bar", "{'a b.wav';'c.wav'}", &fSoundfile0);"#),
        "{out}"
    );
    let single = cpp(r#"process = 0, 0 : soundfile("bar[url:a.wav]", 2) : !, !, _, _;"#);
    assert!(
        single.contains(r#"ui_interface->addSoundfile("bar", "{'a.wav'}", &fSoundfile0);"#),
        "{single}"
    );
}
