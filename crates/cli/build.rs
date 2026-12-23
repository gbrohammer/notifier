fn main() {
    println!("cargo:rerun-if-env-changed=NOTIFIER_RPATH");
    // The AppImage carries libraries next to the program. The old kind of rpath also covers
    // what those libraries load themselves.
    if let Some(path) = std::env::var("NOTIFIER_RPATH").ok().filter(|p| !p.is_empty()) {
        println!("cargo:rustc-link-arg-bins=-Wl,-rpath,{path},--disable-new-dtags");
    }
}
