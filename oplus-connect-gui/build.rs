fn main() {
    // The translation macro reads the catalogs while compiling the crate.
    println!("cargo::rerun-if-changed=locales");
}
