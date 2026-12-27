fn main() {
    println!("cargo:rerun-if-env-changed=SOLO_REPO");
    println!("cargo:rerun-if-env-changed=SOLO_API");
    slint_build::compile("ui/app.slint").expect("the interface does not compile");
    // The target decides, not the machine that builds.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=../../assets/icon.ico");
        winresource::WindowsResource::new()
            .set_icon("../../assets/icon.ico")
            .set("ProductName", "Solo")
            .set("FileDescription", "Solo")
            .compile()
            .expect("cannot add the icon");
    }
}
