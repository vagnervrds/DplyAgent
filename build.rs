use std::fs;
use std::path::Path;

fn main() {
    println!("cargo:rerun-if-changed=build.json");
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=assets/icon.png");

    let mut build_num = "0".to_string();
    let mut build_date = "dev".to_string();

    if Path::new("build.json").exists() {
        if let Ok(content) = fs::read_to_string("build.json") {
            for line in content.lines() {
                let trimmed = line.trim();
                if let Some(rest) = trimmed.strip_prefix("\"build\":") {
                    let val = rest.trim().trim_end_matches(',').trim();
                    if !val.is_empty() {
                        build_num = val.to_string();
                    }
                } else if let Some(rest) = trimmed.strip_prefix("\"last_build_at\":") {
                    let val = rest
                        .trim()
                        .trim_end_matches(',')
                        .trim()
                        .trim_matches('"');
                    if !val.is_empty() {
                        build_date = val.to_string();
                    }
                }
            }
        }
    }

    println!("cargo:rustc-env=DPLY_BUILD_NUMBER={build_num}");
    println!("cargo:rustc-env=DPLY_BUILD_DATE={build_date}");

    #[cfg(target_os = "windows")]
    if Path::new("assets/icon.ico").exists() {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        if let Err(err) = res.compile() {
            println!("cargo:warning=Failed to embed Windows icon: {err}");
        }
    }
}
