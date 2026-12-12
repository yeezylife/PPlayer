use std::process::Command;

fn resolve_build_sha() -> String {
    if let Ok(sha) = std::env::var("ETLP_BUILD_SHA") {
        let trimmed = sha.trim();
        if !trimmed.is_empty() {
            return trimmed.chars().take(7).collect();
        }
    }

    match Command::new("git")
        .args(["rev-parse", "--short=7", "HEAD"])
        .output()
    {
        Ok(output) if output.status.success() => {
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        }
        _ => String::new(),
    }
}

fn main() {
    println!("cargo:rerun-if-env-changed=ETLP_BUILD_CHANNEL");
    println!("cargo:rerun-if-env-changed=ETLP_BUILD_SHA");

    let channel = match std::env::var("ETLP_BUILD_CHANNEL") {
        Ok(val) if val.trim().eq_ignore_ascii_case("nightly") => "nightly",
        _ => "stable",
    };
    let sha = resolve_build_sha();

    println!("cargo:rustc-env=ETLP_BUILD_CHANNEL={channel}");
    println!("cargo:rustc-env=ETLP_BUILD_SHA={sha}");

    tauri_build::build()
}
