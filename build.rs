use std::path::{Path, PathBuf};

fn main() {
    slint_build::compile("ui/app.slint").expect("ui/app.slint");
    voice_clips();
}

/// Builds every assets/voice/*.wav into the exe, as `CLIPS` in voice.rs.
/// With no clips, the list is empty and prompts fall back to the Windows voice.
fn voice_clips() {
    println!("cargo:rerun-if-changed=assets/voice");
    let dir = Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("assets").join("voice");
    let mut wavs: Vec<(String, PathBuf)> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("wav")))
        .filter_map(|p| Some((p.file_stem()?.to_str()?.to_string(), p)))
        .collect();
    wavs.sort();
    let mut s = String::from("pub static CLIPS: &[(&str, &[u8])] = &[\n");
    for (name, path) in wavs {
        s += &format!("    ({name:?}, include_bytes!({:?})),\n", path.display().to_string());
    }
    s += "];\n";
    std::fs::write(Path::new(&std::env::var("OUT_DIR").unwrap()).join("voice.rs"), s).unwrap();
}
