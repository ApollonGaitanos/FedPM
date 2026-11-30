fn main() {
    // Material style της Slint (ακολουθεί αυτόματα light/dark του συστήματος).
    let config = slint_build::CompilerConfiguration::new().with_style("material".into());
    slint_build::compile_with_config("ui/app.slint", config).expect("slint build failed");
}
