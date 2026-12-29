/// Read .env at compile time and bake the values into the binary via
/// `cargo:rustc-env`. The source code then reads them with `option_env!()`.
use std::path::PathBuf;

#[path = "webrtc-sys-local/windows_nvenc.rs"]
mod windows_nvenc;

// The updater must outlive pax.exe. Embed a small AnyCPU WPF executable so
// both Windows release targets can use the same per-user NSIS packaging.
fn build_windows_updater() {
    let framework = PathBuf::from(std::env::var_os("WINDIR").expect("Windows build host"))
        .join("Microsoft.NET/Framework/v4.0.30319");
    let output = PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("PaxUpdater.exe");
    for path in [
        "updater/Updater.cs",
        "updater/Window.xaml",
        "icons/icon.ico",
        "icons/128x128.png",
    ] {
        println!("cargo:rerun-if-changed={path}");
    }
    let result = std::process::Command::new(framework.join("csc.exe"))
        .args([
            "/nologo",
            "/target:winexe",
            "/platform:anycpu",
            "/optimize+",
            "/codepage:65001",
            "/utf8output",
            r"/win32icon:icons\icon.ico",
            r"/resource:icons\128x128.png,logo.png",
            r"/resource:updater\Window.xaml,Window.xaml",
            "/reference:System.Xaml.dll",
        ])
        .arg(format!("/lib:{}", framework.join("WPF").display()))
        .arg("/reference:WindowsBase.dll,PresentationCore.dll,PresentationFramework.dll")
        .arg(format!("/out:{}", output.display()))
        .arg(r"updater\Updater.cs")
        .output()
        .expect("run the Windows .NET Framework C# compiler");
    assert!(
        result.status.success(),
        "Pax updater build failed\n{}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
}

/// Match webrtc-sys-local: find CUDA toolkit with `include/cuda.h` on Linux.
fn linux_cuda_toolkit_root() -> Option<PathBuf> {
    println!("cargo:rerun-if-env-changed=CUDA_HOME");
    println!("cargo:rerun-if-env-changed=CUDA_PATH");

    let mut roots: Vec<PathBuf> = Vec::new();
    if let Ok(p) = std::env::var("CUDA_HOME") {
        roots.push(PathBuf::from(p));
    }
    if let Ok(p) = std::env::var("CUDA_PATH") {
        roots.push(PathBuf::from(p));
    }
    roots.push(PathBuf::from("/usr/local/cuda"));
    roots.push(PathBuf::from("/opt/cuda"));

    for root in roots {
        if root.join("include").join("cuda.h").exists() {
            return Some(root);
        }
    }
    None
}

fn main() {
    tauri_build::build();

    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os == "windows" {
        build_windows_updater();
    }
    if target_os == "windows" && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        // Make Tauri's generated resource.lib available to the library test harness.
        println!("cargo:rustc-link-search=native={}", std::env::var("OUT_DIR").unwrap());
    }
    if target_os == "android" {
        for var in ["ANDROID_NDK_HOME", "NDK_HOME", "LK_CUSTOM_WEBRTC", "LK_DEBUG_WEBRTC"] {
            println!("cargo:rerun-if-env-changed={var}");
        }
        if std::env::var_os("ANDROID_NDK_HOME").is_none() {
            if let Some(ndk) = std::env::var_os("NDK_HOME") {
                std::env::set_var("ANDROID_NDK_HOME", ndk);
            }
        }
        // The WebRTC dependency's linker flags don't propagate to the app library.
        webrtc_sys_build::configure_jni_symbols().expect("configure Android WebRTC JNI exports");
    }

    if matches!(target_os.as_str(), "macos" | "ios") {
        let source = "src/call_notifications/apple.m";
        println!("cargo:rerun-if-changed={source}");
        cc::Build::new()
            .file(source)
            .flag("-fobjc-arc")
            .flag("-fblocks")
            .compile("pax_call_notifications");
        println!("cargo:rustc-link-lib=framework=Foundation");
        if target_os == "ios" {
            let source = "src/app_badge/ios.m";
            println!("cargo:rerun-if-changed={source}");
            cc::Build::new()
                .file(source)
                .flag("-fobjc-arc")
                .flag("-fblocks")
                .compile("pax_ios_badge");
            let source = "src/voice/recording_ios.m";
            println!("cargo:rerun-if-changed={source}");
            cc::Build::new()
                .file(source)
                .flag("-fobjc-arc")
                .flag("-fblocks")
                .compile("pax_recording_ios");
            println!("cargo:rustc-link-lib=framework=AVFoundation");
            println!("cargo:rustc-link-lib=framework=UIKit");
            println!("cargo:rustc-link-lib=framework=UserNotifications");
            println!("cargo:rustc-link-lib=framework=CallKit");
            println!("cargo:rustc-link-lib=framework=PushKit");
        } else {
            let source = "src/commands/notifications/macos_dev.m";
            println!("cargo:rerun-if-changed={source}");
            cc::Build::new()
                .file(source)
                .flag("-fobjc-arc")
                .flag("-fblocks")
                .compile("pax_dev_message_banner");
            let source = "src/webview_recovery.m";
            println!("cargo:rerun-if-changed={source}");
            cc::Build::new()
                .file(source)
                .flag("-fobjc-arc")
                .compile("pax_webview_recovery");
            println!("cargo:rustc-link-lib=framework=WebKit");
            println!("cargo:rustc-link-lib=framework=AppKit");
            println!("cargo:rustc-link-lib=framework=UserNotifications");
        }
    }

    // Declare custom cfg flags so rustc doesn't warn about them.
    println!("cargo:rustc-check-cfg=cfg(has_nvenc)");
    println!("cargo:rustc-check-cfg=cfg(has_vaapi)");
    println!("cargo:rustc-check-cfg=cfg(has_videotoolbox)");

    let manifest_dir = PathBuf::from(
        std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR set by Cargo"),
    );
    let workspace_dotenv = manifest_dir.join("..").join(".env");
    let crate_dotenv = manifest_dir.join(".env");

    // Re-run if either env file changes (root holds most Pax keys; src-tauri can override).
    println!("cargo:rerun-if-changed={}", workspace_dotenv.display());
    println!("cargo:rerun-if-changed={}", crate_dotenv.display());

    // Crate .env first, then workspace root: dotenvy does not override existing vars,
    // so keys only in `../.env` (e.g. PAX_HOMESERVER) are still picked up, while
    // src-tauri can pin overrides like PAX_PUSH_GATEWAY_URL.
    let _ = dotenvy::from_path(&crate_dotenv);
    let _ = dotenvy::from_path(&workspace_dotenv);

    // Every var we want compiled in. If the var is set (in .env or the shell
    // environment), emit it so `option_env!("VAR")` returns `Some(value)`.
    // If unset, we emit nothing and `option_env!` returns `None`.
    let vars = [
        "GIPHY_API_KEY",
        "PAX_HOMESERVER",
        "PAX_SERVER_NAME",
        "PAX_REGISTRATION_TOKEN",
        "PAX_HIDE_SERVER_CONFIG",
        "PAX_PUSH_GATEWAY_URL",
        "PAX_IOS_VOIP_PUSH_GATEWAY_URL",
        "PAX_IOS_BADGE_PUSH_GATEWAY_URL",
        "PAX_UPDATE_TARGET",
    ];

    for var in vars {
        println!("cargo:rerun-if-env-changed={var}");
        if let Ok(val) = std::env::var(var) {
            if !val.is_empty() {
                println!("cargo:rustc-env={var}={val}");
            }
        }
    }

    // ── Hardware encoder availability flags ─────────────────────────────
    //
    // These mirror the detection logic in webrtc-sys-local/build.rs so that
    // codec.rs can make honest fallback decisions at compile time.
    // The cfg flags emitted here are:
    //   has_nvenc         — NVIDIA NVENC (CUDA found at build time)
    //   has_vaapi         — VA-API (Linux x86 only)
    //   has_videotoolbox  — Apple VideoToolbox (macOS / iOS)

    let target_arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();

    match target_os.as_str() {
        "windows" if matches!(target_arch.as_str(), "x86_64" | "aarch64") => {
            if windows_nvenc::include_dir().is_some() {
                // Apply to the final executable, DLL and test harnesses. Without
                // delay loading Windows refuses to launch Pax on non-NVIDIA PCs.
                println!("cargo:rustc-link-arg=/DELAYLOAD:nvcuda.dll");
                println!("cargo:rustc-link-lib=delayimp");
                println!("cargo:rustc-cfg=has_nvenc");
                println!("cargo:warning=Pax: NVENC hardware encoding enabled");
            } else {
                println!("cargo:warning=Pax: building without NVENC hardware encoding");
            }
        }
        "linux" => {
            let x86 = target_arch == "x86_64" || target_arch == "i686";
            let arm = target_arch == "aarch64" || target_arch.contains("arm");

            if x86 {
                // VA-API is always compiled on Linux x86 (libva is dlopened)
                println!("cargo:rustc-cfg=has_vaapi");
            }

            if x86 || arm {
                if linux_cuda_toolkit_root().is_some() {
                    println!("cargo:rustc-cfg=has_nvenc");
                }
            }
        }
        "macos" | "ios" => {
            println!("cargo:rustc-cfg=has_videotoolbox");
        }
        _ => {}
    }
}
