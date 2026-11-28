fn main() {
    // The Windows icon resource is compiled into the exe by `tauri_build::build()`. Cargo only re-runs this
    // script when told a watched file changed, and the icon files are not watched by default: without these
    // lines a new icon.ico is silently ignored and the exe keeps the old icon.
    println!("cargo:rerun-if-changed=icons");
    println!("cargo:rerun-if-changed=tauri.conf.json");
    tauri_build::build()
}
