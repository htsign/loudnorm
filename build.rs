fn main() {
    // The target the app is built for, which names its release file (the compiled code cannot tell it otherwise).
    println!("cargo:rustc-env=LOUDNORM_TARGET={}", std::env::var("TARGET").expect("cargo sets TARGET for build scripts"));
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=build.rs");
    // Decide by the target, not the host (cfg!(windows) would describe the machine running this script).
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        res.compile().expect("failed to embed assets/icon.ico as a Windows resource");
    }
}
