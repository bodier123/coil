use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;

pub fn write(path: impl AsRef<Path>, content: impl AsRef<[u8]>) {
    let path = path.as_ref();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

pub fn fixture() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    let example = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/diamond");
    for package in [".", "client", "parser", "wire"] {
        let src = if package == "." {
            "src/main.rt"
        } else {
            "src/lib.rt"
        };
        for file in ["Coil.toml", src] {
            let relative = Path::new(package).join(file);
            write(
                dir.path().join(&relative),
                fs::read(example.join(relative)).unwrap(),
            );
        }
    }
    dir
}

pub fn coil(dir: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_coil"));
    cmd.current_dir(dir);
    cmd
}

fn check(dir: &Path, args: &[&str], success: bool) -> Output {
    let result = coil(dir).args(args).output().unwrap();
    assert_eq!(
        result.status.success(),
        success,
        "coil {args:?}: {result:?}"
    );
    result
}

pub fn ok(dir: &Path, args: &[&str]) -> String {
    String::from_utf8(check(dir, args, true).stdout).unwrap()
}

pub fn err(dir: &Path, args: &[&str]) -> String {
    String::from_utf8(check(dir, args, false).stderr).unwrap()
}
