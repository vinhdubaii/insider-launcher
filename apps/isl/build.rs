fn main() {
    let config = slint_build::CompilerConfiguration::new()
        .with_style("fluent-dark".into());
    slint_build::compile_with_config("ui/app.slint", config)
        .expect("failed to compile the Slint UI");

    #[cfg(windows)]
    embed_resource::compile("isl.rc", embed_resource::NONE)
        .manifest_optional()
        .expect("failed to embed the application icon");

    println!("cargo::rerun-if-env-changed=ISL_VERSION");
    println!("cargo::rerun-if-changed=isl.rc");
    println!("cargo::rerun-if-changed=assets/icon.ico");
}
