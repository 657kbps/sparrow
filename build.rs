fn main() {
    // Windows defaults to a 1 MiB main-thread stack. Debug builds of the
    // current-thread async runtime can exceed that while polling nested model
    // and tool futures. Match the usual Unix stack budget for the executable
    // (and test harnesses); this reserves address space, not 8 MiB of resident RAM.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
            println!("cargo::rustc-link-arg=/STACK:8388608");
        } else {
            println!("cargo::rustc-link-arg=-Wl,--stack,8388608");
        }
    }
}
