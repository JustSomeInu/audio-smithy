fn main() {
    // Lets paths.rs find `binaries/ffmpeg-<triple>` during `cargo run` / tests.
    println!(
        "cargo:rustc-env=TARGET_TRIPLE={}",
        std::env::var("TARGET").expect("cargo sets TARGET")
    );
    tauri_build::build()
}
