fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winres::WindowsResource::new();
        res.set_icon("icon.ico");
        res.set("ProductName", "Saba-chan");
        res.set("FileDescription", "Saba-chan Game Server Manager CLI");
        res.compile().expect("Failed to compile Windows resources");
    }
}
