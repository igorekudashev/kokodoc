//! Puts the icon and version information into the exe.

fn main() {
    println!("cargo:rerun-if-changed=assets/koko-pdf.ico");
    let mut resource = winresource::WindowsResource::new();
    resource.set_icon("assets/koko-pdf.ico").set("ProductName", "koko-pdf").set("FileDescription", "koko-pdf");
    if let Err(e) = resource.compile() {
        println!("cargo:warning=the exe gets no icon: {e}");
    }
}
