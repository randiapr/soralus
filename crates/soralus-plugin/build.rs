fn main() {
    println!("cargo:rerun-if-changed=../../truce.toml");
    println!("cargo:rerun-if-changed=shim/vst3_ara_proxy.cpp");
    println!("cargo:rerun-if-changed=shim/au_ara_proxy.c");

    if std::env::var_os("CARGO_FEATURE_VST3").is_some() {
        let mut build = cc::Build::new();
        build
            .cpp(true)
            .std("c++17")
            .file("shim/vst3_ara_proxy.cpp")
            .warnings(true);
        if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
            build.flag_if_supported("/EHsc");
        }
        build.compile("soralus_vst3_ara_proxy");
    }

    if std::env::var_os("CARGO_FEATURE_AU").is_some()
        && std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos")
    {
        cc::Build::new()
            .file("shim/au_ara_proxy.c")
            .warnings(true)
            .compile("soralus_au_ara_proxy");
        println!("cargo:rustc-link-lib=framework=AudioToolbox");
    }
}
