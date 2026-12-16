//! Puts the icon and version information into the exe.

fn main() {
    println!("cargo:rerun-if-changed=assets/kokodoc.ico");
    let mut resource = winresource::WindowsResource::new();
    resource.set_icon("assets/kokodoc.ico").set("ProductName", "kokodoc").set("FileDescription", "kokodoc");
    resource.compile().expect("could not embed kokodoc's icon and version information");
}
