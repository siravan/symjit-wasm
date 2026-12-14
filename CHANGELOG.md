# Changelog

## 0.4.0 (2026-12-13)

### New

- `Defuns::add_applet(name, applet)`, as in symjit: a model calls another compiled model
  (`Application::seal`) by name. The applet's code becomes a function of the calling module
  (`applet1`, ... beside `run`; one per applet, however many callers), called as symjit's native
  code calls one (arguments in the `__Arg` slots, the applet in direct mode on the caller's
  frame); the applet's user functions become imports of the module (`user` in the shape), and
  the stack is sized for the deepest chain of calls. The interpreter runs the applet's MIR.
  Compiling a caller checks that the applet is real or complex as it is, with one output, no
  states and a model memory of at most 16 values. `Applet` keeps the code (`WasmCode`) and MIR
  for this. Saved applications record a call of an applet as `applet` (as symjit does) and load
  when the `Defuns` given define it as one; before, such a file was refused. Tested against
  symjit's JIT bit for bit (real and complex, both translators, nested applets, a recursive
  applet) and the interpreter, with 1000 arguments, and with symjit's saves.
- Complex `expm1` and `log1p` (`cplx_expm1`, `cplx_log1p`), as in symjit 2.29.7: in
  `rust/code.rs` for the interpreter and in `js/symjit.mjs` for modules. Both keep their
  accuracy for small |z|, where `exp(z) - 1` and `ln(1 + z)` lose it. Complex models that
  used them failed to compile before. The Node test now compares 32 complex functions with the
  interpreter, with points near 0 and -1.

## 0.3.2 (2026-12-12)

Together with 0.2.1 to 0.3.1, this release answers the bug report and feature requests on
symjit-wasm 0.2.0, and brings the crate in line with symjit 2.29.5. Item numbers below refer to
the 17-item table of the report.

Native symjit 2.29.5 has the same fixes.

### Fixed

| # | Problem | Fix |
|---|---|---|
| 1 | CSE merged `f(x,y)` with `f(y,x)`, and `f(x,x)` with `f(y,y)`: `[x^b, b^x, x^x, b^b]` at (2, 3) gave `[8, 8, 4, 4]` | Calls are hashed as non-commutative, with their arguments in order. Tested on all ordered pairs of 8 parameters, at every opt level, in the interpreter and in modules. |
| 2 | A saved application calling user functions loaded in the other library (wasm or native) without error and gave wrong results | Saved files (`.sjb` version 5, JSON format 2) record the library that wrote them and the kind of every function they call. Loading checks each call against the configuration's `Defuns`: a missing function, or one of another kind, is an error. |
| 3 | User functions named like a built-in (`erf`, `tan`, `power`, ...), or `symbolica_<op>`, were replaced by the built-in, and registering such a name failed with "cannot redefine" | A user function shadows the built-in of the same name on every route: `Expr`, SymPy models, the `Composer`, and Symbolica's `fun` and `external_fun`. The `x^2` and `x^(1/3)` rewrites are skipped for a user's `power` or `cbrt`. Only operators (`abs`, `floor`, `min`, ...) cannot be redefined, and declaring one is an error. |
| 4 | `log` meant log10 in some places and ln in others | Through the `Composer` and Symbolica, `log` is the natural logarithm, real and complex. `log10` is the decimal one (new, real and complex). In SymPy, CellML and `Expr` models a real `log` stays decimal, as SymPy's printer writes it, and `Expr::log10` uses `log10`. |
| 5 | Complex maths in `js/symjit.mjs` was wrong in places: `0^w` was always 0, `tan`/`tanh` overflowed to NaN | The complex functions are ports of num_complex's formulas, which the interpreter uses: `0^0 = 1`, `0^-1` is infinite, `tanh(400 + i)` is 1. The real table is also fixed: `log` is `log10`, `arg` is `atan2(0, x)`, `power` is C's `pow`. |
| 7 | `Config::default()` read `./symjit.toml` or `$SYMJIT_TOML` and printed to stderr, even when a config was passed | Internal code, including the C interface's loads, uses the new `Config::builtin()`, which reads no file. `Config::default()` still reads the file when you call it, and warns at most once. |
| 8 | `Application::load` didn't validate its input: it could abort, silently truncate, or panic | `.sjb` files hold their body's length and end with a checksum. The MIR decodes strictly, and is validated before the code generator or the interpreter runs it: registers, locations, constants, labels, functions, argument counts, and absurd counts. A new fuzz test loads and runs corrupt files natively and as WebAssembly: every one is an error, with no panic or abort. |
| 9 | `load`/`from_json` panicked on a function that wasn't declared | An error (see #2). |
| 10 | `js/symjit.mjs` lacked `erf`, `erfc`, `gamma`, `loggamma`, `Si`, `Ci`, `Shi` and `Chi` | Added, as ports of symjit's own (Cephes) code. A test compares 38 real and 30 complex functions in Node with the interpreter, including ±0, ±∞, NaN, subnormals and large arguments. |
| 12 | Real `arg` always returned 0 | `atan2(0, x)`: 0 or π (NaN for NaN). |
| 13 | `interpret` returned NaN for user functions, and panicked on recursion | The interpreter calls sliced functions (below) and runs recursive models, up to 256 calls deep. It returns errors instead of panicking (new `Application::try_interpret`; `interpret` gives NaN on an error). Functions imported from JavaScript still give NaN there: they exist only in the module's instance. |
| 14 | `Compiler::translate` panicked on truncated text | Truncated or garbage text, unterminated names, non-numeric constants and constant indices out of range are errors. |
| 15 | `Config::set_defuns` panicked if called twice | A second call adds its functions; a function of the same name replaces the earlier one. |

### New: sliced functions (Rust closures)

`Defuns::add_sliced_func` takes a Rust closure of any number of arguments (`&[f64]` or
`&[Complex<f64>]`), as in symjit. This covers part of #11 and the `add_sliced_func` request.

- The interpreter calls it.
- A module calls it through the compiler's own function table. So only the compiler built for
  WebAssembly can make such a module. The module runs in the compiler instance's memory:
  `SymjitModel.compile(bytes, host, compiler.linker)`, and `model.free()` when done. A native
  build refuses such a model.
- The closures must outlive the modules, and a module's bytes are tied to the instance that
  compiled it.

See `docs/WASM.md`, "Sliced functions".

### Changes to check when upgrading

- **`log` through the `Composer` or Symbolica is now ln** in real programs too (#4).
- **The host must supply a user function named like a math function**, such as `erf`.
  `symjit.mjs` no longer falls back to its own: the module's `symjit` section lists such imports
  under `user`, and a missing one is an error.
- **`Defuns` accepts built-in names** and refuses only operators.
- **Saved files are `.sjb` version 5 / JSON format 2.** symjit 2.29.4 and earlier, and
  symjit-wasm 0.2.0, cannot read them correctly. Use symjit 2.29.5. Older files still load here.
- **An empty constant list `[]` in Symbolica text holds no constants** (it used to hold one 0).
- **`num_params` is a minimum**: parameters beyond it are allowed, as in 0.2.0.

### Not done yet (planned for the next release)

- **#6:** an exception inside `run` (for example from a host function) leaves an ordinary
  module's stack pointer lowered. Modules calling sliced functions already restore it.
- **#17, and the first list's memory checks:** `SymjitModel`'s per-call overhead (a new memory
  view, a full clear and copies on every call), and a batched run mode.
- **#11, the rest:** JavaScript user functions with 0 or more than 2 arguments, or more than
  one output, and applets.
- **#16:** the `sympy` feature's generic C names (`load`, `compile`, `add_func`, ...). The
  feature is off by default.

## 0.2.0 (2026-12-09)

symjit's compiler (the `v229` branch) with WebAssembly as its only backend.
