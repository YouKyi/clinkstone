use std::{
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};
fn main() {
    let rustc = std::env::var_os("RUSTC").expect("RUSTC provided by cargo");
    let version = Command::new(rustc)
        .arg("--version")
        .output()
        .expect("version Rust");
    let version = String::from_utf8_lossy(&version.stdout);
    println!(
        "cargo:rustc-env=COMPILER={}",
        version.split_whitespace().nth(1).expect("version")
    );
    println!("cargo:rerun-if-env-changed=SOURCE_DATE_EPOCH");
    let build = match std::env::var("SOURCE_DATE_EPOCH") {
        Ok(epoch) => epoch.parse::<u64>().expect("SOURCE_DATE_EPOCH in seconds") as u128 * 1000,
        Err(_) => SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_millis(),
    };
    println!("cargo:rustc-env=BUILD_TIME={build}");
    for (name, args) in [
        ("LVRS_BRANCH", &["rev-parse", "--abbrev-ref", "HEAD"][..]),
        ("LVRS_COMMIT", &["rev-parse", "--short", "HEAD"][..]),
        ("LVRS_COMMIT_TIME", &["log", "-1", "--format=%ct"][..]),
    ] {
        println!("cargo:rerun-if-env-changed={name}");
        let value = std::env::var(name).ok().or_else(|| {
            Command::new("git")
                .args(args)
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        });
        println!(
            "cargo:rustc-env={name}={}",
            value.as_deref().unwrap_or("unknown")
        );
    }
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=build.rs");
}
