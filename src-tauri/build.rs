fn main() {
    for path in ["src", "../ui", "../profiles", "../docs/portable.txt", "Cargo.toml", "Cargo.lock", "build.rs", "tauri.conf.json", "icons"] {
        println!("cargo:rerun-if-changed={path}");
    }
    let build = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .expect("valid build clock").as_secs();
    println!("cargo:rustc-env=STUDIO_BUILD={build}");
    tauri_build::build()
}
