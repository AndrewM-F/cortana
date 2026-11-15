fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        // Clap's debug command builder exceeds Windows' default 1 MiB stack.
        let argument = if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
            "/STACK:4194304"
        } else {
            "-Wl,--stack,4194304"
        };
        println!("cargo::rustc-link-arg-bin=cortana={argument}");
    }
}
