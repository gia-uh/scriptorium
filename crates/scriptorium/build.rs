fn main() {
    println!(
        "cargo:rustc-env=SCRIPTORIUM_TARGET={}",
        std::env::var("TARGET").unwrap()
    );
}
