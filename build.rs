fn main() {
    let config = slint_build::CompilerConfiguration::new().with_style("fluent-dark".into());
    slint_build::compile_with_config("ui/app.slint", config).expect("Slint-UI kompiliert nicht");

    // App-Icon für clipr.exe (Explorer, Taskleiste, Startmenü)
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/logo/clipr.ico");
        // Gleicher Produktname in jedem Build (Vorgabe für die Signierung); die Version kommt aus Cargo.toml.
        res.set("ProductName", "Clipr");
        res.set("FileDescription", "Clipr");
        res.set("CompanyName", "jonez-x");
        res.set("LegalCopyright", "GPL-3.0");
        res.compile().expect("Windows-Ressourcen kompilieren nicht");
    }
}
