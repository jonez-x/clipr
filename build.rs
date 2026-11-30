fn main() {
    let config = slint_build::CompilerConfiguration::new().with_style("fluent-dark".into());
    slint_build::compile_with_config("ui/app.slint", config).expect("Slint-UI kompiliert nicht");

    // App-Icon für clipr.exe (Explorer, Taskleiste, Startmenü)
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/logo/clipr.ico");
        res.compile().expect("Windows-Ressourcen kompilieren nicht");
    }
}
