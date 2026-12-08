fn main() {
    // Match macOS/Linux 8 MiB main-thread stack on Windows MSVC (default is 1 MiB).
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg=/STACK:8388608");
    }
}
