use std::{env, path::PathBuf, process::Command};
fn main() {
    println!("cargo:rerun-if-changed=portico.rc");
    println!("cargo:rerun-if-changed=../portico-desktop/assets/portico.ico");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let dir = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let msvc = env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    let file = dir.join(if msvc {
        "portico-icon.res"
    } else {
        "portico-icon.o"
    });
    let (var, tool) = if msvc {
        ("RC", "rc.exe")
    } else {
        ("WINDRES", "windres")
    };
    println!("cargo:rerun-if-env-changed={var}");
    let mut cmd = Command::new(env::var_os(var).unwrap_or_else(|| tool.into()));
    if msvc {
        cmd.args(["/nologo", "/fo"]).arg(&file).arg("portico.rc");
    } else {
        cmd.args(["-i", "portico.rc", "-O", "coff", "-o"])
            .arg(&file);
    }
    assert!(
        cmd.status()
            .expect("Windows SDK resource compiler required for the Portico icon")
            .success(),
        "could not build Windows icon resource"
    );
    println!("cargo:rustc-link-arg-bin=portico={}", file.display());
}
