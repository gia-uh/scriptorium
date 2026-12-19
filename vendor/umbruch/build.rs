fn main() {
    // The Windows linker defaults to a smaller main stack than the CLI needs for
    // rendering documents near the parser's nesting limit.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let stack_arg = match std::env::var("CARGO_CFG_TARGET_ENV").as_deref() {
            Ok("msvc") => Some("/STACK:8388608"),
            Ok("gnu") => Some("-Wl,--stack,8388608"),
            _ => None,
        };
        if let Some(stack_arg) = stack_arg {
            println!("cargo:rustc-link-arg-bin=umbruch={stack_arg}");
        }
    }
}
