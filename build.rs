fn main() {
    println!("cargo:rerun-if-changed=assets/on.ico");
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/on.ico");
        res.compile().expect("failed to embed the icon (is the Windows SDK installed?)");
    }
}
