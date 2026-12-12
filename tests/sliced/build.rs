// the closures' trampoline is called through the exported function table (docs/WASM.md)
fn main() {
    if std::env::var("CARGO_CFG_TARGET_FAMILY").as_deref() == Ok("wasm") {
        println!("cargo:rustc-cdylib-link-arg=--export-table");
    }
}
