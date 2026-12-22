//! Links the library with `reloc.ld` (see there).
fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    println!("cargo:rerun-if-changed=reloc.ld");
    println!("cargo:rustc-link-arg-cdylib=-Wl,-T,{dir}/reloc.ld");
}
