fn main() {
    // Embed the app icon (dark tile) into the exe: Explorer, taskbar, Alt-Tab.
    #[cfg(windows)]
    {
        println!("cargo:rerun-if-changed=assets/logo/icon-dark.ico");
        let mut res = winresource::WindowsResource::new();
        res.set_icon_with_id("assets/logo/icon-dark.ico", "1");
        res.compile().expect("failed to embed app icon");
    }

    // transcribe.cpp's Vulkan backend links vulkan-1.lib but doesn't say where
    // it lives; on Windows that's the Vulkan SDK's Lib folder.
    println!("cargo:rerun-if-env-changed=VULKAN_SDK");
    if std::env::var_os("CARGO_FEATURE_GPU").is_some()
        && std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && let Some(sdk) = std::env::var_os("VULKAN_SDK")
    {
        let lib = std::path::Path::new(&sdk).join("Lib");
        println!("cargo:rustc-link-search=native={}", lib.display());
    }
}
