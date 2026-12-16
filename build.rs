fn main() {
    // exe icon (Explorer, Start menu, taskbar); needs rc.exe from the Windows SDK
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        winresource::WindowsResource::new().set_icon("assets/icon.ico").compile().unwrap();
    }
}
