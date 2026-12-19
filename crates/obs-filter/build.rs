fn main() {
    // The plugin is loaded by OBS, which already has libobs in its process.
    // Resolve obs_* symbols at load time instead of linking a libobs binary.
    if cfg!(target_os = "macos") {
        println!("cargo:rustc-link-arg=-Wl,-undefined,dynamic_lookup");
    }

    // Prefer the version supplied by the release workflow (derived from the
    // Git tag), and fall back to Cargo.toml for local builds.
    println!("cargo:rerun-if-env-changed=PLUGIN_VERSION");
    let version = std::env::var("PLUGIN_VERSION")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string());
    println!("cargo:rustc-env=PLUGIN_VERSION={version}");
}
