fn main() {
    // Windows look on Windows/Linux, native-looking Cupertino widgets on macOS. Pure Slint: no Qt, no GPU needed.
    let style = if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") { "cupertino" } else { "fluent" };
    slint_build::compile_with_config("ui/app.slint", slint_build::CompilerConfiguration::new().with_style(style.into())).unwrap();
}
