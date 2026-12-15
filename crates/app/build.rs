//! Puts the icon and version information into the exe.

fn main() {
    println!("cargo:rerun-if-changed=assets/kokodoc.ico");
    let mut resource = winresource::WindowsResource::new();
    resource.set_icon("assets/kokodoc.ico").set("ProductName", "kokodoc").set("FileDescription", "kokodoc");
    if let Err(e) = resource.compile() {
        println!("cargo:warning=the exe gets no icon: {e}");
    }
}
