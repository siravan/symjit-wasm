//! A configuration passed by the caller is the only one in effect: the crate's empty MIRs and
//! builders and the C interface's loads take `Config::builtin()`, not `Config::default()`,
//! which reads `$SYMJIT_TOML` or `./symjit.toml` (symjit 2.29.5, 7b0603d). Its own test
//! binary: it points `SYMJIT_TOML` at a file with `ty = "bytecode"`.
use symjit_wasm::{Compiler, Config};

#[test]
fn only_default_reads_the_file() {
    let dir = std::env::temp_dir().join(format!("symjit-wasm-toml-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("symjit.toml");
    std::fs::write(&path, "ty = \"bytecode\"\n").unwrap();
    std::env::set_var("SYMJIT_TOML", &path);

    assert!(Config::default().is_bytecode());
    assert!(!Config::builtin().is_bytecode());
    // a module is made with the caller's configuration
    let app = Compiler::with_config(Config::builtin())
        .translate(
            "([('add', ('out', 0), [('param', 0), ('const', 0)], 0)], 0, [1.5])".to_string(),
            1,
        )
        .unwrap();
    assert!(app.wasm().is_some());
    std::fs::remove_dir_all(&dir).unwrap();
}
