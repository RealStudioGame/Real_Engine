// Temporary diagnostic: decode every installed VTF and report failures.
use std::path::{Path, PathBuf};

fn vtfs(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            vtfs(&path, out);
        } else if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("vtf"))
        {
            out.push(path);
        }
    }
}

#[test]
fn every_installed_vtf_decodes() {
    let root = Path::new(r"C:\dev\Real_Engine\Real_Engine V0.1.0\dist\real_engine\materials");
    let mut files = Vec::new();
    vtfs(root, &mut files);
    let mut ok = 0;
    let mut failures = Vec::new();
    for path in &files {
        let bytes = std::fs::read(path).expect("read");
        match engine_test::render::vtf::read(&bytes) {
            Ok(image) => {
                ok += 1;
                if image.rgba.len() != image.width * image.height * 4 {
                    failures.push(format!("{}: bad rgba length", path.display()));
                }
            }
            Err(error) => failures.push(format!("{}: {error}", path.display())),
        }
    }
    println!("vtf files: {}, decoded: {}, failed: {}", files.len(), ok, failures.len());
    for failure in &failures {
        println!("FAIL {failure}");
    }
    assert!(failures.is_empty(), "{} vtf files failed to decode", failures.len());
}
