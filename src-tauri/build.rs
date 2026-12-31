/// The GUI, standalone MCP process and credential store must agree even
/// when a build uses a different Tauri identifier and has no runtime env.
fn emit_app_identity() {
    let target = tauri_utils::platform::Target::from_triple(&std::env::var("TARGET").unwrap());
    let (base, _) =
        tauri_utils::config::parse::read_from(target, &std::env::current_dir().unwrap())
            .expect("read Tauri config");
    let extra: serde_json::Value = std::env::var("TAURI_CONFIG")
        .map(|s| serde_json::from_str(&s).expect("parse TAURI_CONFIG"))
        .unwrap_or_default();
    let id = extra
        .get("identifier")
        .unwrap_or(&base["identifier"])
        .as_str()
        .expect("Tauri identifier");
    assert!(
        !id.is_empty()
            && id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b".-".contains(&c))
    );
    // Keep the original service names byte-for-byte. Encode any other id
    // so that it can never alias a production service or a plugin suffix.
    let service = if id == "com.marcel.ssh" {
        id.to_owned()
    } else {
        let hex: String = id.bytes().map(|b| format!("{b:02x}")).collect();
        format!("marcel-profile-{hex}")
    };
    println!("cargo:rerun-if-env-changed=TAURI_CONFIG");
    println!("cargo:rustc-env=MARCEL_APP_IDENTIFIER={id}");
    println!("cargo:rustc-env=MARCEL_KEYCHAIN_SERVICE={service}");
}

fn main() {
    // Gate on the *target* OS, not the host: `#[cfg(windows)]` in a build
    // script matches the host machine, which would leak MSVC linker args
    // (/MANIFESTDEPENDENCY) into Android/iOS cross-compilation and break the
    // NDK clang link step.
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os == "android" {
        // Android 6.0+ understands packed relocations (our minSdk is 24).
        // Use the pre-RELR format so the library still loads on Android 7 and 8.
        println!("cargo:rustc-link-arg-cdylib=-Wl,--pack-dyn-relocs=android");
        // NDK r27 defaults to 4 KiB. Match the optional Linux component so
        // the host library can also load on devices with 16 KiB pages.
        println!("cargo:rustc-link-arg-cdylib=-Wl,-z,max-page-size=16384");
        println!("cargo:rustc-link-arg-cdylib=-Wl,-z,common-page-size=16384");
    }
    if target_os == "windows" {
        use std::fs;
        use std::path::PathBuf;

        let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
        let original_icon_path = PathBuf::from(&manifest_dir).join("icons/icon.ico");

        let temp_icon_dir = PathBuf::from("C:/Windows/Temp/marcel-ssh-icons");
        fs::create_dir_all(&temp_icon_dir).ok();

        let temp_icon_path = temp_icon_dir.join("icon.ico");

        if original_icon_path.exists() {
            fs::copy(&original_icon_path, &temp_icon_path).ok();
        }

        println!("cargo:rustc-env=ICON_PATH={}", temp_icon_path.display());

        // Activate Common Controls v6 for every artifact (app + unit-test harness).
        // Do NOT embed a full RT_MANIFEST resource here: tauri-build already embeds
        // one for the main binary, and a second MANIFEST (name:1) makes link.exe
        // fail with CVT1100 / LNK1123. /MANIFESTDEPENDENCY only injects the
        // dependency into the linker-generated activation context, which is
        // enough to stop cargo-test exes dying with 0xC0000139
        // (STATUS_ENTRYPOINT_NOT_FOUND) when loading comctl32.
        println!(
            "cargo:rustc-link-arg=/MANIFESTDEPENDENCY:type='win32' name='Microsoft.Windows.Common-Controls' version='6.0.0.0' processorArchitecture='*' publicKeyToken='6595b64144ccf1df' language='*'"
        );
    }

    tauri_build::build();
    emit_app_identity();
}
