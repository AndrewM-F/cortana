fn main() {
    let source = "src/supervisor/macos_graphics_memory.c";
    println!("cargo:rerun-if-changed={source}");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        cc::Build::new()
            .file(source)
            .compile("cortana_macos_graphics_memory");
    }
}
