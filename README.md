# symjit-wasm

A stripped-down symjit whose only backend is WebAssembly. It compiles the same models as
symjit (SymPy, `Expr`, Symbolica evaluators, `Composer` programs, saved `.sjb` files) into
self-contained WebAssembly modules, and, having no machine-code generator, executable memory
or threads, it compiles to WebAssembly itself: the compiler runs in a browser next to the
modules it makes. It is meant for symjit in Symbolica's WebAssembly build.

Based on [symjit](https://github.com/siravan/symjit) 2.29.5, with the WebAssembly generator of
`sjb2wasm` ([symjit-utils](https://github.com/siravan/symjit-utils)) as the sole backend:

* removed: the amd64, arm64 and riscv64 backends, `memory.rs` and `machine.rs` (executable
  memory), the assembler, lockstep evaluation, `Matrix`, threads (rayon) and the native
  dependencies (region, libc, hugepage, memmap2, corosensei, rand, wide);
* `Application` holds the module (`wasm()`) and the bytecode interpreter (`interpret`, for
  testing); it has no `exec_*`, `evaluate_*`, `call` or `fast_func`;
* `Applet` is a light struct: the module and the shape of its calls (`Application::seal`); it
  also keeps its code for the modules of models that call it (`Defuns::add_applet`, as
  in symjit: the applet becomes a function of the calling module);
* `Defuns` declares user-defined functions, which the module imports from its host, and holds
  sliced functions (Rust closures, `add_sliced_func`, since 0.3.0), which modules made by the
  compiler built for WebAssembly call through its function table (`docs/WASM.md`); since 0.3.0
  (as symjit 2.29.5) a user function may have the name of a math function, which it shadows,
  and `log` is the natural logarithm through the `Composer` and Symbolica (`log10` the decimal
  one);
* `.sjb` files are read and written as before, with 64-bit fields on 32-bit targets too, and
  so are symjit's JSON application files (`to_json`, `from_json`); since 0.2.1 (symjit 2.29.5's
  `.sjb` version 5 and JSON format 2) a file records the library that wrote it and the kind of
  every function it calls, and loading refuses a file whose functions the configuration does not
  define as that kind; since
  0.2.2 a `.sjb` file holds its body's length and ends with a checksum, and a corrupt file is an
  error; since 0.3.1 the MIR of a loaded file (`.sjb` or JSON) is validated before the generator
  or the interpreter runs it (symjit 2.29.5's `Mir::validate`); since 0.3.2 bad Symbolica
  text is an error instead of a panic;
* the C interface (`rust/sympy.rs`, used by the compiler in the browser) is behind the feature
  `sympy`, off by default.

```bash
cargo build --release                                   # the Rust library (rlib + cdylib)
cargo build --release --target wasm32-unknown-unknown --features sympy   # the compiler for the browser
cargo test                                              # needs node and wabt for the end-to-end tests
cargo test --lib --target wasm32-wasip1 --no-run        # the unit tests as WebAssembly ...
node tests/wasi_run.mjs target/wasm32-wasip1/debug/deps/symjit_wasm-*.wasm   # ... run in Node
```

```rust
use symjit_wasm::{var, Compiler, CompilerType, Config};

let (x, y) = (var("x"), var("y"));
let app = Compiler::with_config(Config::new(CompilerType::Wasm, 0)?)
    .compile(&[x.clone(), y.clone()], &[&x.sin() * &y])?;
let module: &[u8] = app.wasm().unwrap();
```

```js
import { SymjitModel } from "./js/symjit.mjs";
const model = await SymjitModel.compile(module);
model.call([0.5, 2.0]);
```

`examples/mandelbrot2.html` compiles a Mandelbrot model in the browser and paints it on a canvas:
build the compiler (`cargo build --release --target wasm32-unknown-unknown --features sympy`), run
`python3 -m http.server` in the crate's directory and open
`http://localhost:8000/examples/mandelbrot2.html` (`?wasm=<url>` loads the compiler from elsewhere).

`docs/WASM.md` describes the models, the module interface, user-defined functions and the
JavaScript side (`js/symjit.mjs` runs modules, `js/compiler.mjs` drives the compiler compiled
to WebAssembly).

The tests (`tests/wasm.rs`) compile models, validate the modules with `wasm-validate`, run
them in Node and compare them with symjit's JIT (the `symjit` crate, a native-only dev-dependency)
and with the interpreter; one test builds the crate for `wasm32-unknown-unknown` and compiles
models with it in Node. `tests/load_fuzz.rs` loads and runs corrupt saved applications, which
must be errors, never panics or aborts (`SYMJIT_LOAD_FUZZ=N` cases per test, 2000 by default).
