// Bakes the commit this exe is built from into it, so the updater compares what's actually running
// with GitHub, not whatever the source folder happens to have checked out. Also embeds
// assets/vesper.ico as the exe's icon when that file exists.
fn main() {
    let commit = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .unwrap_or_default();
    println!("cargo:rustc-env=VESPER_COMMIT={commit}");
    println!("cargo:rerun-if-changed=.git/HEAD");
    println!("cargo:rerun-if-changed=.git/refs/heads");
    println!("cargo:rerun-if-changed=.git/packed-refs");

    println!("cargo:rerun-if-changed=assets/vesper.ico");
    if std::path::Path::new("assets/vesper.ico").is_file() {
        winresource::WindowsResource::new()
            .set_icon("assets/vesper.ico")
            .compile()
            .expect("embedding assets/vesper.ico");
    }
}
