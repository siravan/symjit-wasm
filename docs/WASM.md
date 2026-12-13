# WebAssembly modules

symjit-wasm compiles a model into a self-contained WebAssembly module (`Application::wasm`),
which a WebAssembly host — a browser, Node, wasmtime — instantiates and runs. The crate itself
compiles to WebAssembly too (`wasm32-unknown-unknown`), so the compiler can run in the browser
next to the modules it makes.

```rust
use symjit_wasm::{var, Compiler, Config, CompilerType};

let (x, y) = (var("x"), var("y"));
let app = Compiler::with_config(Config::new(CompilerType::Wasm, 0)?)
    .compile(&[x.clone(), y.clone()], &[x.sin(), y.cos()])?;
std::fs::write("model.wasm", app.wasm().unwrap())?;
```

```js
import { SymjitModel } from "./js/symjit.mjs";
const model = await SymjitModel.compile(bytes);   // bytes: the module
model.call([0.5, 1.0]);                           // Float64Array [sin(0.5), cos(1.0)]
```

## Models

All of symjit's front ends produce modules:

* `Compiler::compile`/`compile_params` (`Expr` models), and the JSON of SymPy models through
  the C interface (`compile`, as symjit's Python package encodes them);
* `Compiler::translate` and `Translator` (Symbolica evaluators: their instructions as JSON or
  in the text form of `export_instructions`);
* `Composer` programs;
* saved applications (`Application::load` of a `.sjb` file, from symjit 2.22 on or from this
  crate; the files are exchanged with symjit both ways). From version 5 (symjit 2.29.5, this
  crate 0.2.1) a file names its writer (`Application::PRODUCER`, `sjb_producer`), holds the
  configuration's extended options (`Config::opt_ext`) and the kind of each function it calls
  (`Config::call_kind`): `unary`, `binary`, `unary_complex`, `binary_complex` (imported here),
  `builtin`, `self`, `sliced` (`Defuns::add_sliced_func`) and `applet` (`Defuns::add_applet`). Loading checks them against the `Defuns` given: a missing function or one of another
  kind is an error. Since
  0.2.2 (with symjit 2.29.5) the body follows its length and ends with an FNV-1a checksum,
  checked before parsing; the MIR is decoded strictly (an undecodable instruction is an error
  instead of the end of the program). Since 0.3.1 the loaded MIR is validated (`Mir::validate`,
  from symjit 2.29.5): registers, locations, constants, labels, functions, subroutines, argument
  counts, and counts far beyond what the code uses are checked, so that a corrupt or hand-made
  file is an error instead of a panic, an abort or a module writing outside its frame.

Symbolica instructions with a loop (a backward `goto` whose temporaries carry values from one
iteration to the next) need the direct translator (`Config::set_direct`, option bit 0x4000,
`options({direct: true})` in `js/compiler.mjs`): the default one turns the instructions into SSA
form, which assumes forward-only code. `examples/mandelbrot.html` is such a loop.

`CompilerType::Wasm` (the default; symjit's native type names, `native`, `amd`, `arm`, ...,
select it too) makes the module; `CompilerType::ByteCode` makes none and leaves only the
bytecode interpreter (`Application::interpret`), which is kept for testing.

What is supported: loading and storing states, observables, parameters and stack slots;
constants; real and complex arithmetic (including `stable_math`); powers, `sqrt`, `Abs`,
roundings; comparisons, `And`/`Or`/`Not`, `Min`/`Max`, `Piecewise`; the loops, if/else blocks
and gotos of Symbolica evaluators and `Composer` programs; `Sum`/`Product` loops; math functions
and user-defined functions, imported from the host; sliced functions (Rust closures,
`Defuns::add_sliced_func`); applets (other compiled models, `Defuns::add_applet`); recursive
calls (`Defuns::add_self`).

Not supported: compression mode (`compress` has no effect here) and the SIMD, thread and
fast-complex options of symjit (they have no effect: a module evaluates one point per call).
A function body larger than 7,654,321 bytes (the JavaScript API's limit; the largest Symbolica
evaluators) is rejected.

Numerically, a module computes what the bytecode interpreter computes. `fastmath` has no
effect: WebAssembly has no fused multiply-add, and with `fastmath` off the module computes the
bits of symjit's native code for arithmetic (the tests check this against symjit 2.28's JIT).
Differences: `round` rounds halves to even (as symjit's aarch64 and riscv64 code), the sign
and payload of a NaN result are the host's, and imported functions are as accurate as the
host's (JavaScript's `Math` is not glibc's).

## User-defined functions (`Defuns`)

A module cannot call into the process that compiled it, so a user-defined function is a
declaration — its name and number of arguments — and the module imports it from the host:

```rust
let mut df = Defuns::new();
df.add_func("hyp", 2)?;            // real: (f64, f64) -> f64, imported as symjit.hyp
df.add_unary_complex("twice")?;    // complex: (re, im) -> (re, im), imported as symjit.cplx_twice
df.add_self("me");                 // the model itself (a recursive call)
config.set_defuns(df);
```

Functions take one or two arguments (complex functions one or two complex arguments) and are
called like the math functions. A model calls them as `Expr::unary("name", &x)` /
`Expr::binary`, as a SymPy function of that name, or as a Symbolica external function. The
bytecode interpreter cannot call them (it returns NaN). The JavaScript host supplies them:

```js
const model = await SymjitModel.compile(bytes, {
    hyp: (x, y) => Math.hypot(x, y),
    cplx_twice: (re, im) => [2 * re, 2 * im],
});
```

### Names: shadowing, operators, `log`

As in symjit 2.29.5, a user function may have the name of a math function (`erf`, `tan`,
`power`, ...): it shadows the built-in function on every route (`Expr`, SymPy, the `Composer`'s
`append_fun` and `append_external_fun`, Symbolica's `fun` and `external_fun`; the rewrites of
`x^2` and `x^(1/3)` are skipped for the user's `power` and `cbrt`). The module imports it under
that name and the host must supply it (`symjit.mjs` does not fall back to its `MATH`: the
shape's `user` lists such imports). Operators (`abs`, `floor`, `min`, ...) are compiled inline
and cannot be redefined: declaring one is an error.

`log` is the natural logarithm through the `Composer` and Symbolica, real and complex; `log10`
is the decimal one. In models (SymPy, CellML JSON, `Expr`), a real `log` stays decimal
(`Expr::log10` is `log10`, `Expr::ln` natural).

## Sliced functions (Rust closures)

As in symjit, `Defuns::add_sliced_func` adds a Rust closure of any number of arguments (`f64`
for real models, `Complex<f64>` for complex ones; not JavaScript functions):

```rust
df.add_sliced_func("f", Box::new(|a: &[f64]| a[0] * a[1] + a[2]))?;
df.add_sliced_func("g", Box::new(|a: &[Complex<f64>]| a[0] * a[0]))?;
```

The call takes symjit's path: the arguments are saved in the `__Arg` stack slots and symjit's
trampoline `f(env, args, num_args, result) -> bool` calls the closure. The bytecode interpreter
calls it directly. A module calls it with `call_indirect` through the compiler's function table,
with `env`, `args` and `result` addresses in the compiler's memory, so

* only the compiler built for WebAssembly (wasm32) can make such a module, linked with
  `--export-table` (this crate's `build.rs` adds it to its cdylib; a program embedding the crate
  in its own WebAssembly binary must add it too). A native build refuses the model
  ("the WebAssembly backend does not support the sliced function ...");
* the module is *shared*: it imports the compiler's memory and table (below) and runs beside the
  compiler instance that made it, linked by `js/symjit.mjs`;
* the closures must outlive the modules: they are freed with the last `Defuns` holding them.

```js
// `df`: the address of a Defuns made in Rust by an export of the compiler's binary
const bytes = compiler.translate(instructions, 3, options(), df);
const model = await SymjitModel.compile(bytes, {}, compiler.linker);
model.evaluate([2, 3, 4]);
model.free();                         // its block of the compiler's memory
compiler.exports.finalize_defuns(df); // after the models
```

`tests/sliced/` is such a binary (the crate plus `sliced_defuns`, two closures), tested by
`sliced_functions_run_in_webassembly`. A shared module's addresses are those of the instance
that compiled it: its bytes cannot run in another instance or be saved for later.

## Applets (models calling models)

As in symjit, `Defuns::add_applet` lets a model call another compiled model, sealed by
`Application::seal`:

```rust
let f = inner.compile()?.seal()?;   // f(x, y): its arguments are its parameters
let mut df = Defuns::new();
df.add_applet("f", f);
config.set_defuns(df);              // the model calls `f` like any function
```

The applet's code becomes a function of the calling module (`applet1`, `applet2`, ... beside
`run`): no import, nothing for the host to link. An applet called by several models, or by
the model and by another applet, is included once; its user-defined functions are imports of
the calling module (listed in `user`), and an applet calling sliced functions makes the module
shared. Each applet keeps its own `run`-like frame on the module's stack, which is sized for
the deepest chain of calls. The interpreter runs the applet's MIR.

An applet is called as symjit's native code calls one, and as a model calls itself
(`add_self`): its arguments in the caller's `__Arg` stack slots are its parameters, it runs in
direct mode with its model memory at the start of the caller's stack frame, and its output is
the result. Compiling a model that calls it checks that the applet is real or complex as the
model is, has one output (re, im if complex), no states, and a model memory of at most 16 values
(the spill area it is written to).

## Module interface

```wat
(import "symjit" "<name>" (func (param f64) (result f64)))                     ;; unary
(import "symjit" "<name>" (func (param f64 f64) (result f64)))                 ;; binary
(import "symjit" "cplx_<name>" (func (param f64 f64) (result f64 f64)))         ;; complex
(import "symjit" "cplx_<name>" (func (param f64 f64 f64 f64) (result f64 f64))) ;; complex
(memory (export "memory") n)
(global (export "__heap_base") i32)
(func (export "run") (param $mem i32) (param $states i32) (param $idx i32)
                     (param $params i32) (result i32))
(func (export "fast") (param $x0 f64) ... (result f64))   ;; some models
(func $applet1 (param i32 i32 i32 i32) (result i32))       ;; applets, as `run` (not exported)
;; custom section "symjit": the call shape (JSON)
```

A shared module (a model calling sliced functions) differs:

```wat
(import "symjit" "__indirect_function_table" (table 0 funcref))  ;; the compiler's
(import "symjit" "memory" (memory 0))                             ;; the compiler's, re-exported
(global (export "__stack_pointer") (mut i32))  ;; the top of the stack, set by the host
(global (export "__stack_limit") (mut i32))    ;; its lowest address, set by the host
(global (export "__stack_size") i32)           ;; the stack it needs
;; no "__heap_base", no "fast"
```

`SymjitModel` allocates the stack, parameters and model memory in the compiler's memory
(`symjit_alloc`), sets the two globals and restores the stack pointer after each call.

* **Imports.** Only the functions the model uses, from the module `"symjit"`, under symjit's
  names (`sin`, `exp`, `ln`, `log10`, `power`, `atan2`, `arcsinh`, `erf`, `gamma`, ...; complex
  ones as `cplx_<name>`, taking and returning (re, im) pairs) and the user-defined ones.
* **Memory.** Addresses below `__heap_base` hold the stack `run` uses; the host places its
  data at or above `__heap_base` (one free 64 KiB page at first; `memory.grow` for more).
* **`run`** returns 0, or 1 if its stack is exhausted (a deep recursion). Pointers are byte
  offsets into the memory; values are f64, a complex value two of them (re, im).
  * Direct: `run(mem, 0, 0, params)`. `mem` holds the states, then the observables, then the
    diffs of an ODE model; `params` the parameters. A Symbolica or `Composer` model has no
    states: its inputs are at `params` and its outputs at `mem`.
  * Indirect: `run(0, states, idx, params)`. `states` is a table of (i32 ptr, i32 len) pairs,
    one per state and then one per observable, each an f64 array; `run` reads element `idx` of
    the state arrays and writes element `idx` of the observable arrays.
* **`fast`** (models without parameters, with one output and at most 1000 states): the states
  as arguments, the output as the result.
* **The `symjit` custom section** describes the calls, so that the module's bytes are all a host
  needs: `{"version":1, "states", "obs", "params", "diffs", "mem", "complex", "fast", "user"}`
  (counts in f64 values; `mem` is the size of the model memory; `user` the imports that are
  user-defined functions, which the host must supply even when named like a math function). JavaScript reads it with
  `WebAssembly.Module.customSections(module, "symjit")`.

## JavaScript

`js/symjit.mjs` (no dependencies; browsers and Node) runs modules:

* `MATH`: symjit's math functions, real and complex, in JavaScript (its `power` is C's `pow`:
  `Math.pow(1, Infinity)` is NaN, C's 1);
* `SymjitModel.compile(bytes, host)` (asynchronous: browsers limit synchronous compilation on
  the main thread to small modules) and `SymjitModel.fromModule(module, host)`;
* `model.call(states, params)` for models of states, `model.evaluate(inputs)` for Symbolica and
  `Composer` models, `model.evaluateMatrix(args, n)` for n points in a row-major array (the
  layout of symjit's `evaluate_matrix`), `model.fast(...)`; `model.shape` is the custom section.

`js/compiler.mjs` drives the compiler compiled to WebAssembly
(`cargo build --release --target wasm32-unknown-unknown --features sympy` → `symjit_wasm.wasm`, about 1.2 MB,
no imports) through the C interface (`rust/sympy.rs`):

```js
import { SymjitCompiler, options } from "./js/compiler.mjs";
import { SymjitModel } from "./js/symjit.mjs";

const compiler = await SymjitCompiler.load(await (await fetch("symjit_wasm.wasm")).arrayBuffer());
const bytes = compiler.translate(instructions, 2, options({ optLevel: 2 }));  // Symbolica
const model = await SymjitModel.compile(bytes);
model.evaluate([0.5, 1.5]);
```

`compiler.compile(json, opt, functions)` takes a SymPy model's JSON; `functions` declares its
user-defined functions (`{name: arity}` or `{name: [arity, "complex"]}`).

## Inspecting a module

```bash
wasm-validate model.wasm
wasm2wat model.wasm          # with local names (ret, temp, r0, ...)
wasm-objdump -x model.wasm   # sections, imports, exports, the `symjit` section
```

## Implementation

`rust/wasm/encoder.rs` encodes modules (instructions, LEB128, sections); its encodings are
pinned against wabt's `wat2wasm` by `rust/wasm/tests.rs`, generated with
`python3 rust/wasm/gen_tests.py > rust/wasm/tests.rs`. `rust/wasm/mod.rs` (`WasmGenerator`)
implements the `Generator` trait: MIR registers become locals, stack slots live below
`__heap_base`, constants are `f64.const` immediates, and the body is buffered until `seal`.
`rust/wasm/flow.rs` structures the jumps: basic blocks in nested `block`s inside a `loop`,
forward jumps as `br`, backward jumps and subroutine returns through a `br_table` dispatcher.
The generator comes from `sjb2wasm` (symjit-utils), which compiles saved MIR; here it is
symjit's only backend, run by `Application::with_mir` after the MIR is optimized (and lowered
to real operations by `Complexifier` for a complex model).
