fn main() {
    // The default style follows the platform: Fluent on Windows, Cupertino on macOS, Cosmic on Linux.
    slint_build::compile("ui/app.slint").expect("the interface compiles");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=assets/icon.ico");
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        res.set("ProductName", "IC-7300 Controller");
        res.set("FileDescription", "IC-7300 Controller");
        if let Err(e) = res.compile() {
            println!("cargo:warning=no icon embedded: {e}");
        }
    }
}
