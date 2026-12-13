fn main() {
    println!("cargo:rerun-if-changed=assets/headset.ico");
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/headset.ico");
        res.compile().expect("failed to embed the icon (is the Windows SDK installed?)");
    }
}
