use std::time::{SystemTime, UNIX_EPOCH};

fn main() {
    // The plugin is loaded by OBS, which already has libobs in its process.
    // Resolve obs_* symbols at load time instead of linking a libobs binary.
    if cfg!(target_os = "macos") {
        println!("cargo:rustc-link-arg=-Wl,-undefined,dynamic_lookup");
    }

    // Re-run this build script when source or bundled presets change so the
    // build timestamp updates for uncommitted local verification builds too.
    println!("cargo:rerun-if-env-changed=PLUGIN_VERSION");
    println!("cargo:rerun-if-env-changed=PLUGIN_BUILD_TIME");
    println!("cargo:rerun-if-changed=../../crates/vc-core/src");
    println!("cargo:rerun-if-changed=../../crates/obs-filter/src");
    println!("cargo:rerun-if-changed=../../presets");

    // Prefer the version supplied by the release workflow (derived from the
    // Git tag), and fall back to Cargo.toml for local builds.
    let version = std::env::var("PLUGIN_VERSION")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string());
    println!("cargo:rustc-env=PLUGIN_VERSION={version}");

    // Build time lets us distinguish local rebuilds even when the version
    // number is unchanged. Format it as 24-hour HH:MM:SS UTC.
    // OBS shows this as `v<VERSION> (<BUILD_TIME>)`. We intentionally use a
    // build timestamp instead of a commit hash so uncommitted changes get a
    // new visible value after rebuilding. (Keep this implementation note out
    // of the public DESIGN.md.)
    let build_time = std::env::var("PLUGIN_BUILD_TIME")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(current_utc_hms);
    println!("cargo:rustc-env=PLUGIN_BUILD_TIME={build_time}");
}

fn current_utc_hms() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    let hour = (seconds / 3_600) % 24;
    let minute = (seconds / 60) % 60;
    let second = seconds % 60;
    format!("{hour:02}:{minute:02}:{second:02} UTC")
}
