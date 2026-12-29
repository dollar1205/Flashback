#[cfg(target_os = "linux")]
#[test]
fn nvenc_start_with_incomplete_driver_inventory() {
    use std::process::Command;
    let exe = std::env::temp_dir().join(format!("flashback-nv-start-{}", std::process::id()));
    let compiled = Command::new("cc")
        .args([
            "-std=c11",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-O2",
            "-Inative",
            "tests/nv_start.c",
            "-o",
        ])
        .arg(&exe)
        .status()
        .unwrap();
    assert!(compiled.success());
    let result = Command::new(&exe).status();
    std::fs::remove_file(exe).unwrap();
    assert!(result.unwrap().success());
}
