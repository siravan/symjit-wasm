// The compiler built for WebAssembly (`--target wasm32-unknown-unknown`, the cdylib that
// js/compiler.mjs loads) exports its function table: a module that calls a sliced function
// (`Defuns::add_sliced_func`) calls symjit's trampoline through it (docs/WASM.md). A program
// that embeds this crate in its own WebAssembly binary links with `--export-table` as well.
fn main() {
    if std::env::var("CARGO_CFG_TARGET_FAMILY").as_deref() == Ok("wasm") {
        println!("cargo:rustc-cdylib-link-arg=--export-table");
    }
}
