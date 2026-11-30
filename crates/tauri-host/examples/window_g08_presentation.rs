//! G08 on-screen Metal drawable presentation benchmark.
#[cfg(target_os = "macos")]
#[path = "g08_presentation/macos.rs"]
mod macos;

#[cfg(target_os = "macos")]
fn main() {
    macos::run();
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("G08 drawable presentation timing requires macOS Metal");
    std::process::exit(1);
}
